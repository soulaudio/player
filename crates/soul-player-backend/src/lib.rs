//! Headless desktop-player backend service: the command/event/DTO types, a
//! `soul-audio-tags` library scan, the app-command → `soul_audio_control::Player`
//! translation + state projection, and a threaded `AudioPlayer` actor. Owns all
//! backend logic; the UI head (soul-player-host + app) is thin plumbing
//! over this crate.
//!
//! Sink-generic: the actor builds the sink on the pump thread, so a `!Send`
//! device sink works, and this crate stays free of `cpal` (the host injects it).
#![forbid(unsafe_code)]
// Documentation is a CI gate, not just a culture: every public item on this
// cross-layer IPC surface (commands, events, DTOs, the library/actor API) must
// carry a doc comment, so a new undocumented `pub` item fails the build.
#![deny(missing_docs)]

// Install the counting pass-through allocator in the TEST build only, so the data-
// pipeline profiling run (`bench_data_pipeline_at_scale`) can measure allocations during
// bake / load / views. Declaring a `#[global_allocator]` is SAFE; only the trait impl
// (in `alloc-probe`) is `unsafe`, so this crate stays unsafe-free.
#[cfg(test)]
#[global_allocator]
static PROFILE_PROBE: alloc_probe::Counting = alloc_probe::Counting;

// Licensing guard: AAC is a Via LA patent pool and a clean-room decoder doesn't clear it, so
// soul-audio-core keeps AAC decode behind an opt-in `aac` feature that shipped soul products
// (this player included) must leave OFF. Cargo unifies features across the whole graph, so
// this fails the BUILD if anything in it turns AAC on.
const _: () = assert!(
    !soul_audio_core::AAC_ENABLED,
    "soul-audio-core's `aac` feature is on: shipped soul products must not decode AAC (patent \
     licensing). Remove `features = [\"aac\"]` wherever it was added."
);

pub mod actor;
pub mod album;
pub mod art;
pub mod driver;
pub mod fingerprint;
pub mod identify;
pub mod library;
pub mod loudness;
pub mod lyrics_dto;
pub mod metadata;
mod track_source;
pub mod types;

#[cfg(test)]
pub(crate) mod testutil;

pub use actor::AudioPlayer;
pub use album::{
    DiscSection, album_identity_key, album_tracklist, disc_track_key,
    is_unlocated_album_identity_key, unlocated_album_identity_key,
};
pub use art::{Cover, cover_bytes};
pub use driver::{
    OutputConfig, RgInfo, ServicePlayer, VolumeState, apply_command, apply_default_change,
    project_queue, project_signal_path, project_tick,
};
pub use fingerprint::{Fingerprint, fingerprint_file, fingerprint_pcm};
pub use identify::{AcousticId, IdentifyCache};
pub use library::{
    AlbumEntry, IdRemap, IncrementalBuild, IndexBlob, Library, NoopPersister, RootScan,
    ScanStatePersister, SideFileLocation, SideImage, SideLookup, SideView, empty_index_blob,
};
pub use metadata::{
    EmbedWriter, MetaField, MetadataWrite, OverlayStore, TrackEdit, WriteReport, apply_overrides,
};
pub use soul_audio_catalog::{BrowseAxis, GhostReason, ImageFormat, SideKind, SideRole, TrackRef};
/// The importer's reusable scan cache + its version tag, surfaced so the host can
/// persist it (warm startup) through the one backend contract. `Identity` /
/// `Metadata` are the two halves a head persists separately (each with its own
/// version), and `journal` the move-journal the host truncates after persisting.
/// `Ghost`/`RelinkError` are the missing-files surface the host exposes to a head
/// (list vanished tracks, relink one to a user-picked file, forget it for good) -
/// but the relink/purge OPERATIONS now live on `soul_audio_library::LibraryStore`
/// (reached via the host's `relink_ghost`/`purge_ghosts`), not as raw importer
/// free functions handed out here.
pub use soul_audio_import::{
    CoverChoice, Ghost, IDENTITY_VERSION, Identity, Metadata, RelinkError, SCAN_CACHE_VERSION,
    ScanCache, ScanPhase, ScanProgress, SkipReason, SkippedGroup, journal, load_covers,
};
pub use soul_audio_loudness::LoudnessMetrics;
pub use types::{
    AlbumUidRef, ArtistCredit, Command, Event, LoudnessAnalysisMode, PlayState, QueueState,
    RepeatMode, ReplayGainMode, SignalPath, SourceCodec, SourceFormat, Tick, TrackLoudness,
    TrackSegment, TrackView, field_bits,
};
