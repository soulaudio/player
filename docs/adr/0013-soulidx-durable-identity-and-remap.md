# ADR 0013: Durable identity: the uid is the stable key, the TrackId is volatile

- Status: Accepted
- Date: 2026-12-09 (recorded; the decision predates this record)
- Enforced by: `a_library_swap_sends_a_remap_that_follows_the_song`, `remap_ids_translates_held_ids_across_a_swap` in `crates/soul-player-host/src/lib.rs`; `id_remap_follows_a_track_whose_id_shifted_after_an_insert`, `id_remap_returns_none_for_a_track_that_became_a_ghost` in `crates/soul-player-backend/src/library.rs`; `remap_queue_drops_a_ghost_from_the_upcoming`, `remap_queue_keeps_a_queued_currently_playing_song_across_a_shift` in `crates/soul-player-backend/src/driver.rs`

## Context

Every piece of user data (a playlist entry, a custom cover, a measured loudness) must survive
a file being renamed, moved, retagged, or a whole library re-scanned, without ever attaching
to the wrong song. The failure this prevents is uid reuse: if the volatile id a running
session holds were treated as durable, inserting an album (which renumbers later ids) or
re-baking the library would silently repoint held references at different songs.

## Decision

Identity is two layers, and only the stable one is durable:

- A `TrackRef { source_uid, uid }` is the **durable** key: minted once, never reused within a
  source (purging a ghost never frees its uid). All user data keys on it.
- A `TrackId` (the `u32` the UI and player actor hold) is **per-bake and volatile**: never
  persisted, never compared across a swap.
- On every library swap the host builds an `IdRemap` (old `TrackId` -> old `TrackRef` -> new
  `TrackId`) and rewrites every held id (queue/current/preload via `Command::RemapIds`, UI
  routes via `WatchUpdate::remap`). An id that no longer resolves is dropped, never silently
  repointed. The queue follows the song, not the id.

## Consequences

- A rescan, insert, or retag never loses user data or plays the wrong song.
- Every place that holds a `TrackId` across a swap must route it through the remap; a new cache
  that skips it is a latent bug the enforcing tests guard against.
- Rejected alternatives: one id layer (persist the TrackId) is the uid-reuse bug by
  construction; repointing an unresolved id to a nearest match silently plays the wrong song.
