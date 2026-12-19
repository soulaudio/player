//! The dev-only hardware device manager (the Device button next to Settings).
//!
//! This module owns the [`DevicesState`] slice of `State`, the [`DeviceKind`]
//! registry (so future hardware plugs in, see [`registry`]), and the background
//! USB hotplug watcher that feeds connect and disconnect events from the host's
//! pure-Rust transport (`soul_player_host::hardware`) into `State.devices`. The
//! dialog view lives in `crate::views::devices`.
//!
//! The whole feature is gated by [`enabled`]: debug builds, or any build with
//! `SOUL_AUDIO_PLAYER_DEVICE_MANAGER` set (a release end-to-end escape hatch, mirroring
//! `SOUL_AUDIO_PLAYER_DEMO`). In a shipped release it never watches and never renders.
#![forbid(unsafe_code)]
// Staged wiring: the `DeviceKind` capability flags (diagnostics / updatable /
// importable) are read by the Phase 2 to 4 dialog sections, not yet in Phase 1.
#![allow(dead_code)]

use rune::{AppHandle, Tx};
use soul_player_host::hardware::{self, HardwareEvent, HardwareInfo};

use crate::State;

mod import;
mod registry;

pub(crate) use import::{ImportDiff, ImportProgress, ImportSummary};
pub(crate) use registry::DeviceKind;
pub(crate) use soul_player_host::firmware_flash::{self, FlashProgress};
pub(crate) use soul_player_host::firmware_update::FirmwareUpdate;

/// The firmware-update check's state for the dialog: idle until it opens, then
/// checking, then the result. Lives on `State.firmware_update`.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum FirmwareCheck {
    /// Not yet checked (or reset because nothing is connected).
    #[default]
    Idle,
    /// A check is running in the background.
    Checking,
    /// The check finished with this result.
    Done(FirmwareUpdate),
}

/// The firmware-flash (DFU update) progress for the dialog. Lives on `State.flash`.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum FlashState {
    /// No flash in progress.
    #[default]
    Idle,
    /// A flash is running; carries the live [`FlashProgress`].
    Flashing(FlashProgress),
    /// The image was written; the device swapped + rebooted onto it (on trial).
    Succeeded,
    /// The flash failed, with a reason for the dialog.
    Failed(String),
}

impl FlashState {
    /// Whether a flash is currently in flight (drives the frame clock so the
    /// progress bar animates, see `state_ops::spectrum_poll`).
    pub(crate) fn is_running(&self) -> bool {
        matches!(self, FlashState::Flashing(_))
    }
}

/// The library-import progress for the dialog. Lives on `State.import`.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum ImportState {
    /// No import in progress.
    #[default]
    Idle,
    /// An import is running; carries the live [`ImportProgress`].
    Running(ImportProgress),
    /// The import finished, with a summary of what it wrote.
    Succeeded(ImportSummary),
    /// The import failed, with a reason for the dialog.
    Failed(String),
}

impl ImportState {
    /// Whether an import is currently in flight (drives the frame clock so the
    /// progress bar animates, see `state_ops::spectrum_poll`).
    pub(crate) fn is_running(&self) -> bool {
        matches!(self, ImportState::Running(_))
    }
}

/// The device sync-preview (diff) state for the dialog. Lives on `State.import_diff`.
/// Non-destructive: computing it only stats the device. Reset to `Idle` when the
/// selection changes, so a stale preview never misleads.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum DiffState {
    /// Not computed (or invalidated by a selection change).
    #[default]
    Idle,
    /// A device check is running in the background.
    Checking,
    /// The check finished: how much of the selection is new vs already present.
    Ready(ImportDiff),
    /// The check failed, with a reason for the dialog.
    Failed(String),
}

/// The SD-format (#37) state for the dialog. Lives on `State.format`. Destructive +
/// privileged: the actual format runs in a UAC-elevated self-relaunch.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum FormatState {
    /// No format in progress (and the confirm is not armed).
    #[default]
    Idle,
    /// The user clicked Format; the typed drive-letter confirmation is showing.
    Arming,
    /// The elevated format is running (UAC + the raw-volume write).
    Running,
    /// The card was reformatted FAT32 (it is now empty; re-import to refill).
    Succeeded,
    /// The format failed or was declined at the UAC prompt, with a reason.
    Failed(String),
}

impl FormatState {
    /// Whether an elevated format is in flight (drives the frame-clock pulse).
    pub(crate) fn is_running(&self) -> bool {
        matches!(self, FormatState::Running)
    }
}

/// Which tab of the device dialog is showing: read-only diagnostics, or the
/// management actions (firmware update, and later library / DSP import).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DeviceTab {
    /// Identity, firmware, storage, and health diagnostics (read-only).
    #[default]
    Info,
    /// Firmware update + library / DSP import actions.
    Manage,
}

/// Where the device manager stands: nothing recognised is connected, or a
/// recognised device is present.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum DevicesState {
    /// No recognised Soul Audio device is connected.
    #[default]
    Disconnected,
    /// A recognised device is connected.
    Connected(ConnectedDevice),
}

/// A connected, recognised device: its kind (from the registry), the cached USB
/// identity, and whatever the vendor protocol returned (version, storage,
/// diagnostics; see [`hardware::DeviceReport`]).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ConnectedDevice {
    /// Which recognised hardware this is.
    pub(crate) kind: DeviceKind,
    /// The device's cached USB identity (ids, version, strings).
    pub(crate) info: HardwareInfo,
    /// The live vendor-protocol report (version, storage, diagnostics).
    pub(crate) report: hardware::DeviceReport,
}

impl DevicesState {
    /// Fold a host hotplug event into the slice. A `Connected` for a recognised
    /// kind becomes the shown device; an unrecognised one is ignored. A
    /// `Disconnected` clears the state only when it is the device on show.
    pub(crate) fn apply(&mut self, event: HardwareEvent) {
        match event {
            HardwareEvent::Connected(info, report) => {
                if let Some(kind) = registry::match_device(info.vid, info.pid) {
                    *self = DevicesState::Connected(ConnectedDevice { kind, info, report });
                }
            }
            HardwareEvent::Disconnected(info) => {
                if let DevicesState::Connected(shown) = self
                    && shown.info.vid == info.vid
                    && shown.info.pid == info.pid
                    && shown.info.serial == info.serial
                {
                    *self = DevicesState::Disconnected;
                }
            }
        }
    }

    /// The connected device, if any.
    pub(crate) fn connected(&self) -> Option<&ConnectedDevice> {
        match self {
            DevicesState::Connected(c) => Some(c),
            DevicesState::Disconnected => None,
        }
    }
}

/// Whether the dev-only device manager is available in this build: debug builds,
/// or any build with `SOUL_AUDIO_PLAYER_DEVICE_MANAGER` set (a release end-to-end escape
/// hatch, mirroring `SOUL_AUDIO_PLAYER_DEMO`). Both the sidebar button and the hotplug
/// watch are gated on this, so a shipped release has neither.
pub(crate) fn enabled() -> bool {
    cfg!(debug_assertions) || std::env::var_os("SOUL_AUDIO_PLAYER_DEVICE_MANAGER").is_some()
}

/// Start the background USB hotplug watch (only when [`enabled`]). It reports a
/// connected Soul Audio device's identity into `State.devices` and clears it on
/// disconnect. Spawned once at launch; runs for the process lifetime on its own
/// thread. All USB work is pure-Rust and in-process (ADR 0020).
pub(crate) fn start(ah: AppHandle<State>) {
    if !enabled() {
        return;
    }
    let keys = registry::match_keys();
    let spawned = std::thread::Builder::new()
        .name("device-watch".into())
        .spawn(move || {
            hardware::watch(keys, |event| {
                ah.update(move |s: &mut State, _tx: &mut Tx| {
                    let was_connected = s.devices.connected().is_some();
                    s.devices.apply(event);
                    // Auto-open the dialog on a fresh connect so the device, with its
                    // diagnostics and the Flash firmware action, is visible without
                    // clicking the Device button, and run the firmware-update check
                    // (mirrors opening it by hand via `toggle_device_manager`).
                    if !was_connected && s.devices.connected().is_some() {
                        s.devices_open = true;
                        check_update(s);
                    }
                });
            });
        });
    if let Err(e) = spawned {
        tracing::warn!("device watch thread failed to start: {e}");
    }
}

/// The connected device's reported version as a plain string for the update check
/// (the full semver when the device answered, else the coarse `bcdDevice`).
fn device_version(dev: &ConnectedDevice) -> String {
    match &dev.report.info {
        Some(i) => format!("{}.{}.{}", i.fw_major, i.fw_minor, i.fw_patch),
        None => format!(
            "{}.{}",
            dev.info.bcd_device >> 8,
            dev.info.bcd_device & 0xff
        ),
    }
}

/// Start a firmware-update check for the connected device, off-thread, folding the
/// result into `State.firmware_update` via the `AppHandle` (mirrors `updater`). A
/// no-op when nothing is connected or a check is already running.
pub(crate) fn check_update(s: &mut State) {
    if matches!(s.firmware_update, FirmwareCheck::Checking) {
        return;
    }
    let Some(dev) = s.devices.connected() else {
        s.firmware_update = FirmwareCheck::Idle;
        return;
    };
    let version = device_version(dev);
    let Some(ah) = s.app_handle.clone() else {
        return;
    };
    s.firmware_update = FirmwareCheck::Checking;
    std::thread::spawn(move || {
        let result = soul_player_host::firmware_update::check_latest(&version);
        ah.update(move |s: &mut State, _tx: &mut Tx| {
            s.firmware_update = FirmwareCheck::Done(result);
        });
    });
}

/// Download the firmware image at `asset_url` (the `.bin` from the GitHub release the
/// update check found) and flash it to the connected device over USB DFU, off-thread,
/// streaming [`FlashProgress`] into `State.flash` via the `AppHandle` (mirrors
/// [`check_update`]). A no-op when nothing is connected or a flash is already running.
pub(crate) fn flash_firmware(s: &mut State, asset_url: String) {
    if matches!(s.flash, FlashState::Flashing(_)) {
        return;
    }
    let Some(dev) = s.devices.connected() else {
        return;
    };
    let (vid, pid) = (dev.info.vid, dev.info.pid);
    let Some(ah) = s.app_handle.clone() else {
        return;
    };

    s.flash = FlashState::Flashing(FlashProgress::Fetching { done: 0, total: 0 });
    std::thread::spawn(move || {
        // One progress channel for the whole update (fetch + DFU). A reader thread folds
        // each FlashProgress into State; it ends when every Sender has dropped.
        let (tx, rx) = std::sync::mpsc::channel::<FlashProgress>();
        let ah_progress = ah.clone();
        let reader = std::thread::spawn(move || {
            while let Ok(progress) = rx.recv() {
                ah_progress.update(move |s: &mut State, _tx: &mut Tx| {
                    s.flash = FlashState::Flashing(progress);
                });
            }
        });

        // Download the release asset first (the DFU download needs the bytes),
        // streaming byte progress as `Fetching`. The closure only borrows `tx`
        // (`Sender::send` takes `&self`), so `tx` is still owned afterwards to hand to
        // the DFU phase, which consumes it and thereby ends the reader.
        let fetched = soul_player_host::firmware_update::download_asset_with_progress(
            &asset_url,
            |done, total| {
                let _ = tx.send(FlashProgress::Fetching { done, total });
            },
        );
        let firmware = match fetched {
            Ok(bytes) => bytes,
            Err(e) => {
                drop(tx);
                let _ = reader.join();
                let msg = format!("downloading the firmware release failed: {e}");
                ah.update(move |s: &mut State, _tx: &mut Tx| s.flash = FlashState::Failed(msg));
                return;
            }
        };

        // Flash it (this consumes `tx`, so the reader ends when the flash returns).
        let result = firmware_flash::update_firmware(vid, pid, &firmware, tx);
        let _ = reader.join();
        ah.update(move |s: &mut State, _tx: &mut Tx| {
            s.flash = match result {
                Ok(()) => FlashState::Succeeded,
                Err(e) => FlashState::Failed(e.0),
            };
        });
    });
}

/// Resolve the device's drive and the selected albums' local track sources, shared by
/// [`import_library`] and [`compute_import_diff`]. `Err` carries a dialog-ready reason
/// (nothing selected or connected, the drive not found, or no local files to import).
/// The device's own drive is picked from the storage size it reports over the vendor
/// protocol, so an unrelated USB stick or the debug probe's drive is never written to.
fn gather_import(s: &State) -> Result<(std::path::PathBuf, Vec<import::TrackSource>), String> {
    if s.import_selection.is_empty() {
        return Err("select at least one album to import".to_owned());
    }
    let total = match s.devices.connected() {
        Some(dev) => dev.report.storage.map_or(0, |st| st.total_bytes),
        None => return Err("no device connected".to_owned()),
    };
    let dest = soul_player_host::hardware::find_device_drive(total).ok_or_else(|| {
        "couldn't find the device's drive; is it mounted as a USB drive?".to_owned()
    })?;

    // Gather the selected albums' tracks from the library, then resolve each to its
    // source file path (remote-only tracks resolve to `None` and are skipped).
    let chosen: Vec<_> = s
        .library
        .iter()
        .filter(|t| s.import_selection.contains(&t.album_key))
        .collect();
    let ids: Vec<u32> = chosen.iter().map(|t| t.id).collect();
    let tracks: Vec<import::TrackSource> = chosen
        .iter()
        .zip(s.host.paths_of(&ids))
        .filter_map(|(t, path)| {
            path.map(|src| import::TrackSource {
                src,
                artist: t.artist.as_deref().map(str::to_owned),
                album: t.album.as_deref().map(str::to_owned),
            })
        })
        .collect();
    if tracks.is_empty() {
        return Err("the selected albums have no local files to import".to_owned());
    }
    Ok((dest, tracks))
}

/// Compute the device sync preview for the current selection (how much is new vs already
/// on the device), off-thread, into `State.import_diff`. Non-destructive: it only stats
/// the device, never writes or deletes, and uses the same size check the import's skip
/// uses, so the preview matches what [`import_library`] would actually copy. A no-op
/// while a check is already running.
pub(crate) fn compute_import_diff(s: &mut State) {
    if matches!(s.import_diff, DiffState::Checking) {
        return;
    }
    let (dest, tracks) = match gather_import(s) {
        Ok(v) => v,
        Err(e) => {
            s.import_diff = DiffState::Failed(e);
            return;
        }
    };
    let Some(ah) = s.app_handle.clone() else {
        return;
    };
    s.import_diff = DiffState::Checking;
    std::thread::spawn(move || {
        let items = import::plan_tracks(&tracks, &dest);
        let mut diff = import::diff_items(&items);
        // Mirror preview: manifest-recorded files no longer in the selection, which a
        // mirror sync would remove (conservative; excludes playlists).
        let manifest = import::read_manifest(&dest);
        let keep = import::managed_paths(&items, &dest, &[]);
        (diff.extra_files, diff.extra_bytes) = import::preview_extras(&dest, &manifest, &keep);
        ah.update(move |s: &mut State, _tx: &mut Tx| {
            // Ignore a result whose selection changed out from under it (reset to Idle).
            if matches!(s.import_diff, DiffState::Checking) {
                s.import_diff = DiffState::Ready(diff);
            }
        });
    });
}

/// Import the albums selected in `State.import_selection` from the player's own library
/// onto the connected device's (writable) drive over USB, off-thread, streaming
/// [`ImportProgress`] into `State.import` (mirrors [`flash_firmware`]). The device's
/// drive is found automatically from the storage size it reports (the device appears as
/// a normal USB drive, firmware WRITE(10), #102). A no-op when nothing is connected or
/// an import is already running.
pub(crate) fn import_library(s: &mut State) {
    if matches!(s.import, ImportState::Running(_)) {
        return;
    }
    let (dest, tracks) = match gather_import(s) {
        Ok(v) => v,
        Err(e) => {
            s.import = ImportState::Failed(e);
            return;
        }
    };
    // When the toggle is on, also write the user's playlists as `.m3u8` on the device.
    // Gathered here (needs the library + playlist store on the main thread); the worker
    // writes them after the copy, keeping only entries whose files landed on the device.
    let playlists = if s.import_playlists {
        gather_playlists(s)
    } else {
        Vec::new()
    };
    // Mirror: after copying, prune device files (that THIS importer recorded in its
    // manifest) which are no longer in the selection. Never touches the user's own files.
    let mirror = s.import_mirror;
    // Loudness the player already measured, to stamp into the baked device index (by
    // audio key) so the device can normalize volume without re-decoding over USB.
    let loudness = s.host.loudness_snapshot();
    // The player's EQ/DSP profiles in the shared exchange JSON the firmware reads, to
    // write onto the device (opt-in) so it reproduces the same sound.
    let dsp_json = if s.import_dsp {
        crate::config::profiles_to_json(&s.profile_set).ok()
    } else {
        None
    };
    let Some(ah) = s.app_handle.clone() else {
        return;
    };

    s.import = ImportState::Running(ImportProgress::Scanning);
    std::thread::spawn(move || {
        let items = import::plan_tracks(&tracks, &dest);
        // Stream progress: the importer calls back with each ImportProgress; a reader
        // thread folds each into State. The channel closes when the import returns.
        let (tx, rx) = std::sync::mpsc::channel::<ImportProgress>();
        let ah_progress = ah.clone();
        let reader = std::thread::spawn(move || {
            while let Ok(progress) = rx.recv() {
                ah_progress.update(move |s: &mut State, _tx: &mut Tx| {
                    s.import = ImportState::Running(progress);
                });
            }
        });
        let result = import::copy_items(&items, |p| {
            let _ = tx.send(p);
        });
        drop(tx);
        let _ = reader.join();
        // After the files land, write any gathered playlists (filtered to what is now
        // on the device), update the import manifest, and (if mirror) prune the device
        // files we previously placed that are no longer selected.
        let result = result.map(|mut summary| {
            summary.playlists = import::write_playlists(&dest, &playlists);
            let managed = import::managed_paths(&items, &dest, &playlists);
            let old = import::read_manifest(&dest);
            let new_manifest = if mirror {
                let (removed, _bytes) = import::prune_extras(&dest, &old, &managed);
                summary.removed = removed;
                managed
            } else {
                old.union(&managed).cloned().collect()
            };
            let _ = import::write_manifest(&dest, &new_manifest);
            // Bake the firmware-read catalog (.soulidx + art.blob) from the final device
            // tree (after the copy and any mirror prune), so the device browses the
            // library fast and shows cover art. Best-effort: a bake failure leaves the
            // copied files intact, the device just falls back to walking the FAT.
            summary.indexed =
                soul_player_host::device_catalog::bake_device_catalog(&dest, &loudness).is_ok();
            // Write the player's EQ/DSP profiles next to the catalog (opt-in). The bake
            // above created `.soulidx/`; the firmware reads this shared exchange JSON.
            if let Some(json) = &dsp_json {
                summary.dsp =
                    std::fs::write(dest.join(".soulidx").join("profiles.json"), json).is_ok();
            }
            summary
        });
        ah.update(move |s: &mut State, _tx: &mut Tx| {
            s.import = match result {
                Ok(summary) => ImportState::Succeeded(summary),
                Err(e) => ImportState::Failed(format!("import failed: {e}")),
            };
        });
    });
}

/// Gather the user's playlists as device `.m3u8` payloads for the import worker: each
/// playlist resolved to its live tracks (in entry order), each track mapped to the
/// device-relative path [`import::plan_tracks`] will place it at, with `#EXTINF`
/// metadata. Remote-only (unresolvable to a local file) entries are dropped, since they
/// cannot be on the device. Runs on the main thread (needs the library + playlist store).
fn gather_playlists(s: &State) -> Vec<(String, Vec<import::M3uEntry>)> {
    use std::collections::HashMap;
    let by_id: HashMap<u32, &crate::TrackView> = s.library.iter().map(|t| (t.id, t)).collect();
    let mut out = Vec::new();
    for pl in s.playlists.list() {
        let Some(entries) = s.playlists.get(pl.id).map(|p| &p.entries) else {
            continue;
        };
        let resolved = s.host.resolve_playlist(entries);
        let ids: Vec<u32> = resolved.resolved.iter().flatten().copied().collect();
        if ids.is_empty() {
            continue;
        }
        let m3u: Vec<import::M3uEntry> = ids
            .iter()
            .zip(s.host.paths_of(&ids))
            .filter_map(|(id, path)| {
                let src = path?; // remote-only tracks resolve to None: not on the device
                let tv = by_id.get(id)?;
                let ts = import::TrackSource {
                    src,
                    artist: tv.artist.as_deref().map(str::to_owned),
                    album: tv.album.as_deref().map(str::to_owned),
                };
                Some(import::M3uEntry {
                    rel_path: import::device_rel_path(&ts)?,
                    duration_secs: if tv.duration_secs > 0.0 {
                        tv.duration_secs.round() as i64
                    } else {
                        -1
                    },
                    artist: tv.artist.as_deref().unwrap_or_default().to_owned(),
                    title: tv.title.as_deref().unwrap_or_default().to_owned(),
                })
            })
            .collect();
        if !m3u.is_empty() {
            out.push((String::from(&*pl.name), m3u));
        }
    }
    out
}

/// An album as a selectable import row: its key, title, artist, and track count, built
/// from the player's library. Sorted by artist then album for a stable checklist.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ImportAlbum {
    /// The album's stable key (`TrackView::album_key`), the selection id.
    pub(crate) key: u32,
    /// Album title (or "Unknown Album").
    pub(crate) title: String,
    /// Album artist (or "Unknown Artist").
    pub(crate) artist: String,
    /// How many library tracks the album has.
    pub(crate) tracks: usize,
}

/// The connected library's albums, for the import checklist. Groups `State.library` by
/// `album_key`, sorted by artist then title. Cheap enough for the dialog (not a hot path).
pub(crate) fn import_albums(s: &State) -> Vec<ImportAlbum> {
    use std::collections::HashMap;
    let mut by_key: HashMap<u32, ImportAlbum> = HashMap::new();
    for t in &s.library {
        let entry = by_key.entry(t.album_key).or_insert_with(|| ImportAlbum {
            key: t.album_key,
            title: t
                .album
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or("Unknown Album")
                .to_owned(),
            artist: t
                .artist
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or("Unknown Artist")
                .to_owned(),
            tracks: 0,
        });
        entry.tracks += 1;
    }
    let mut albums: Vec<ImportAlbum> = by_key.into_values().collect();
    albums.sort_by(|a, b| a.artist.cmp(&b.artist).then(a.title.cmp(&b.title)));
    albums
}

/// Which axis the import checklist groups the library by. The selection itself stays
/// keyed by `album_key` underneath; the artist axis just toggles an artist's albums.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ImportAxis {
    /// One row per album (the default).
    #[default]
    Albums,
    /// One row per artist, toggling all of that artist's albums (tri-state).
    Artists,
}

/// An artist as a selectable import row: its name, the album keys it spans (the
/// selection unit), and totals.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ImportArtist {
    /// Display name (or "Unknown Artist").
    pub(crate) name: String,
    /// The album keys under this artist (what a tri-state toggle selects).
    pub(crate) album_keys: Vec<u32>,
    /// Album count.
    pub(crate) albums: usize,
    /// Track count.
    pub(crate) tracks: usize,
}

/// The library's artists for the import checklist, grouped from `State.library` and
/// sorted by name. Each carries the album keys it spans.
pub(crate) fn import_artists(s: &State) -> Vec<ImportArtist> {
    use std::collections::{BTreeSet, HashMap};
    let mut by: HashMap<String, (BTreeSet<u32>, usize)> = HashMap::new();
    for t in &s.library {
        let name = t
            .artist
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("Unknown Artist")
            .to_owned();
        let entry = by.entry(name).or_default();
        entry.0.insert(t.album_key);
        entry.1 += 1;
    }
    let mut out: Vec<ImportArtist> = by
        .into_iter()
        .map(|(name, (keys, tracks))| ImportArtist {
            albums: keys.len(),
            album_keys: keys.into_iter().collect(),
            tracks,
            name,
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// How many of `album_keys` are in the import selection: none, some, or all. Drives
/// an artist row's tri-state checkbox.
pub(crate) fn import_selection_state(s: &State, album_keys: &[u32]) -> SelectionState {
    let selected = album_keys
        .iter()
        .filter(|k| s.import_selection.contains(k))
        .count();
    if selected == 0 {
        SelectionState::None
    } else if selected == album_keys.len() {
        SelectionState::All
    } else {
        SelectionState::Some
    }
}

/// Tri-state of a group (artist) selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectionState {
    None,
    Some,
    All,
}

/// A rough byte estimate for the current import selection, from each track's duration
/// and a per-format average bitrate. Instant (no disk I/O), so it can recompute as the
/// selection changes; the actual copy reports exact sizes. Lossless formats vary a lot,
/// so this is a fit guide, not a guarantee.
pub(crate) fn import_estimated_bytes(s: &State) -> u64 {
    s.library
        .iter()
        .filter(|t| s.import_selection.contains(&t.album_key))
        .map(|t| {
            let bps = u64::from(format_bitrate_bps(t.format.as_deref()));
            (t.duration_secs.max(0.0) * bps as f64 / 8.0) as u64
        })
        .sum()
}

/// Rough average bitrate (bits/sec) by uppercased format label, for size estimates.
fn format_bitrate_bps(format: Option<&str>) -> u32 {
    match format.unwrap_or_default().to_ascii_uppercase().as_str() {
        "WAV" | "AIFF" | "AIF" => 1_411_000, // CD PCM
        "DSF" | "DFF" | "DSD" => 5_600_000,  // DSD64
        "MP3" | "AAC" | "M4A" | "OGG" | "OPUS" => 256_000,
        // FLAC / ALAC / APE / WV and anything unknown: a CD-ish lossless average.
        _ => 900_000,
    }
}

/// Toggle one album's membership in the import selection.
pub(crate) fn toggle_import_album(s: &mut State, album_key: u32) {
    if !s.import_selection.remove(&album_key) {
        s.import_selection.insert(album_key);
    }
    s.import_diff = DiffState::Idle; // the preview no longer matches the selection
}

/// Toggle whether a device import also writes the user's playlists as `.m3u8`.
pub(crate) fn toggle_import_playlists(s: &mut State) {
    s.import_playlists = !s.import_playlists;
}

/// Toggle mirror mode: whether a device import removes previously-imported files no
/// longer in the selection (scoped to the import manifest). Invalidates the sync
/// preview, since it changes what the next import would do.
pub(crate) fn toggle_import_mirror(s: &mut State) {
    s.import_mirror = !s.import_mirror;
}

/// Toggle whether a device import also writes the player's EQ/DSP profiles to the device.
pub(crate) fn toggle_import_dsp(s: &mut State) {
    s.import_dsp = !s.import_dsp;
}

/// The elevated self-relaunch entry (#37). When argv carries `--format-volume <letter>
/// <label> <expected_bytes>`, FAT32-format that device volume and return the process exit
/// code (`0` ok, `1` failed); `None` on a normal launch. Runs in the admin-elevated
/// instance that [`format_device`] spawns, doing only the format with no GUI/State setup.
pub(crate) fn format_cli() -> Option<i32> {
    let args: Vec<String> = std::env::args().collect();
    let pos = args.iter().position(|a| a == "--format-volume")?;
    let letter = args.get(pos + 1).and_then(|s| s.chars().next())?;
    let label = args.get(pos + 2).map_or("SOULSD", String::as_str);
    let expected = args
        .get(pos + 3)
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    match soul_player_host::device_format::format_removable_volume(letter, label, expected) {
        Ok(()) => {
            println!("formatted {letter}: as FAT32");
            Some(0)
        }
        Err(e) => {
            eprintln!("format failed: {e}");
            Some(1)
        }
    }
}

/// Format the connected device's SD as FAT32 (#37), off-thread, via a UAC-elevated
/// self-relaunch (`--format-volume`), folding the result into `State.format`. Resolves the
/// device's own drive from its reported capacity (never a random removable drive), then
/// re-launches this exe elevated for the privileged raw-volume write. A no-op when nothing
/// is connected or a format is already running.
pub(crate) fn format_device(s: &mut State) {
    if matches!(s.format, FormatState::Running) {
        return;
    }
    let total = match s.devices.connected() {
        Some(dev) => dev.report.storage.map_or(0, |st| st.total_bytes),
        None => return,
    };
    let Some(dest) = soul_player_host::hardware::find_device_drive(total) else {
        s.format = FormatState::Failed("couldn't find the device's drive".to_owned());
        return;
    };
    let Some(letter) = drive_letter(&dest) else {
        s.format = FormatState::Failed("the device drive has no drive letter".to_owned());
        return;
    };
    let Ok(exe) = std::env::current_exe() else {
        s.format = FormatState::Failed("couldn't locate the player executable".to_owned());
        return;
    };
    let Some(ah) = s.app_handle.clone() else {
        return;
    };
    s.format = FormatState::Running;
    std::thread::spawn(move || {
        // Elevate a fresh instance to run `--format-volume`; it does only the format and
        // exits. The UAC prompt + the format both block this worker thread.
        let status = runas::Command::new(&exe)
            .arg("--format-volume")
            .arg(letter.to_string())
            .arg("SOULSD")
            .arg(total.to_string())
            .status();
        ah.update(move |s: &mut State, _tx: &mut Tx| {
            s.format = match status {
                Ok(st) if st.success() => FormatState::Succeeded,
                Ok(st) => FormatState::Failed(format!("the format helper exited with {st}")),
                Err(e) => FormatState::Failed(format!("couldn't launch the elevated format: {e}")),
            };
        });
    });
}

/// The drive letter of a Windows mount path like `F:\`, if any.
fn drive_letter(mount: &std::path::Path) -> Option<char> {
    mount
        .to_str()
        .and_then(|s| s.chars().next())
        .filter(|c| c.is_ascii_alphabetic())
}

/// Add or remove a set of albums (by key) from the import selection. Used by the
/// checklist's "select all / clear" over whatever albums are currently visible (so it
/// respects an active search filter).
pub(crate) fn set_import_albums(s: &mut State, keys: &[u32], selected: bool) {
    for &key in keys {
        if selected {
            s.import_selection.insert(key);
        } else {
            s.import_selection.remove(&key);
        }
    }
    s.import_diff = DiffState::Idle; // the preview no longer matches the selection
}

/// Close the device dialog and refresh its state: reset the transient flash + tab to
/// their defaults, and re-run the firmware-update check so the next open starts clean
/// and reflects any change made while it was open.
pub(crate) fn close_device_dialog(s: &mut State) {
    s.devices_open = false;
    s.devices_tab = DeviceTab::default();
    s.flash = FlashState::Idle;
    s.import = ImportState::Idle;
    s.import_selection.clear();
    s.import_search = rune::TextEdit::new("");
    s.import_axis = ImportAxis::default();
    s.import_diff = DiffState::Idle;
    s.import_playlists = false;
    s.import_mirror = false;
    s.import_dsp = false;
    s.format = FormatState::Idle;
    s.format_confirm = rune::TextEdit::new("");
    check_update(s);
}

/// A connected Listener for UI/render tests in other modules (the device dialog needs
/// a `DevicesState::Connected`, and `registry` is private to this module). Reports a
/// storage size so the import's drive auto-detect has something to match.
#[cfg(test)]
pub(crate) fn test_connected_device() -> DevicesState {
    let kind = registry::match_device(0x1209, 0x0001).expect("the Listener is a known device");
    DevicesState::Connected(ConnectedDevice {
        kind,
        info: HardwareInfo {
            vid: 0x1209,
            pid: 0x0001,
            bcd_device: 0x0003,
            product: Some("Soul Audio Listener".to_owned()),
            manufacturer: Some("Soul Audio".to_owned()),
            serial: Some("TEST".to_owned()),
        },
        report: hardware::DeviceReport {
            info: None,
            storage: Some(soul_player_host::soul_usb_protocol::Storage {
                present: true,
                total_bytes: 256_000_000_000,
                free_bytes: 100_000_000_000,
            }),
            status: None,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use soul_player_host::soul_usb_protocol::{DeviceInfo, Model, Status, Storage};

    fn info(vid: u16, pid: u16, serial: &str) -> HardwareInfo {
        HardwareInfo {
            vid,
            pid,
            bcd_device: 0x0102,
            product: Some("Soul Audio Listener".to_owned()),
            manufacturer: Some("Soul Audio".to_owned()),
            serial: Some(serial.to_owned()),
        }
    }

    /// The vendor-protocol report a real Listener on firmware 0.3.0 returns:
    /// a decoded identity, a ~256 GB SD with ~100 GB free, and SD mounted +
    /// exported as mass storage (status bits `0x07`).
    fn report_0_3_0() -> hardware::DeviceReport {
        hardware::DeviceReport {
            info: Some(DeviceInfo {
                protocol_version: 1,
                fw_major: 0,
                fw_minor: 3,
                fw_patch: 0,
                fw_dirty: false,
                model: Model::Listener,
                hw_rev: 0,
                git_short: *b"d8258c1\0\0\0\0\0",
            }),
            storage: Some(Storage {
                present: true,
                total_bytes: 256_000_000_000,
                free_bytes: 100_000_000_000,
            }),
            status: Some(Status {
                sd_present: true,
                sd_mounted: true,
                usb_mass_storage_active: true,
                filesystem_error: false,
            }),
        }
    }

    #[test]
    fn connecting_a_known_device_shows_it() {
        let mut s = DevicesState::default();
        assert_eq!(s, DevicesState::Disconnected);
        s.apply(HardwareEvent::Connected(
            info(0x1209, 0x0001, "ABC"),
            hardware::DeviceReport::default(),
        ));
        let shown = s.connected().expect("the known device is shown");
        assert_eq!(shown.kind.name, "Soul Audio Listener");
        assert_eq!(shown.info.serial.as_deref(), Some("ABC"));
    }

    #[test]
    fn an_unknown_device_is_ignored() {
        let mut s = DevicesState::default();
        s.apply(HardwareEvent::Connected(
            info(0x1209, 0x9999, "ABC"),
            hardware::DeviceReport::default(),
        ));
        assert_eq!(s, DevicesState::Disconnected);
    }

    #[test]
    fn disconnecting_the_shown_device_clears_it() {
        let mut s = DevicesState::default();
        s.apply(HardwareEvent::Connected(
            info(0x1209, 0x0001, "ABC"),
            hardware::DeviceReport::default(),
        ));
        s.apply(HardwareEvent::Disconnected(info(0x1209, 0x0001, "ABC")));
        assert_eq!(s, DevicesState::Disconnected);
    }

    #[test]
    fn a_different_unit_disconnecting_leaves_the_shown_one() {
        let mut s = DevicesState::default();
        s.apply(HardwareEvent::Connected(
            info(0x1209, 0x0001, "ABC"),
            hardware::DeviceReport::default(),
        ));
        s.apply(HardwareEvent::Disconnected(info(0x1209, 0x0001, "XYZ")));
        assert!(matches!(s, DevicesState::Connected(_)));
    }

    #[test]
    fn registry_keys_and_lookup_agree() {
        assert_eq!(registry::match_keys(), vec![(0x1209, 0x0001)]);
        assert!(registry::match_device(0x1209, 0x0001).is_some());
        assert!(registry::match_device(0x1209, 0x0002).is_none());
    }

    #[test]
    fn a_connected_device_projects_its_reported_version_storage_and_health() {
        // End to end from the UI's state perspective: a Connected event carrying the
        // full vendor report folds into a shown device whose version, storage, and
        // health are exactly what the dialog renders.
        let mut s = DevicesState::default();
        s.apply(HardwareEvent::Connected(
            info(0x1209, 0x0001, "ABC"),
            report_0_3_0(),
        ));
        let dev = s.connected().expect("the Listener is shown");
        assert_eq!(dev.kind.name, "Soul Audio Listener");
        // The dialog shows the full semver when the device answered.
        assert_eq!(device_version(dev), "0.3.0");
        assert_eq!(
            dev.report.info.as_ref().and_then(|i| i.git_short_str()),
            Some("d8258c1"),
        );
        // Storage figures the dialog derives from the report.
        let storage = dev.report.storage.expect("storage reported");
        assert_eq!(storage.used(), Some(156_000_000_000));
        assert_eq!(storage.free(), Some(100_000_000_000));
        // Health flags the diagnostics section shows.
        let status = dev.report.status.expect("status reported");
        assert!(status.sd_present && status.sd_mounted && status.usb_mass_storage_active);
        assert!(!status.filesystem_error);
    }

    #[test]
    fn old_firmware_without_a_vendor_answer_falls_back_to_the_bcd_version() {
        // A device that enumerates but gives no vendor report (old firmware, or a
        // stalled query) still shows a version: the coarse `bcdDevice` (0x0102).
        let mut s = DevicesState::default();
        s.apply(HardwareEvent::Connected(
            info(0x1209, 0x0001, "ABC"),
            hardware::DeviceReport::default(),
        ));
        let dev = s.connected().expect("the Listener is shown");
        assert_eq!(dev.report.info, None);
        assert_eq!(device_version(dev), "1.2");
    }

    #[test]
    fn closing_the_dialog_resets_the_transient_tab_and_flash_state() {
        // `close_device_dialog` clears the dialog's transient state so the next open
        // starts clean. (It also re-runs the update check, a no-op here without an
        // `AppHandle`.) Exercised on a bare headless `State`.
        let mut s = State::new(soul_player_host::PlayerHandle::recording());
        s.devices_open = true;
        s.devices_tab = DeviceTab::Manage;
        s.flash = FlashState::Failed("stale error from a previous attempt".to_owned());
        close_device_dialog(&mut s);
        assert!(!s.devices_open);
        assert_eq!(s.devices_tab, DeviceTab::Info);
        assert_eq!(s.flash, FlashState::Idle);
    }
}
