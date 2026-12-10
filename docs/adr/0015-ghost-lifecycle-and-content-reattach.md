# ADR 0015: Ghosts are purged only on explicit action; data re-attaches by content

- Status: Accepted
- Date: 2026-12-09 (recorded; the decision predates this record)
- Enforced by: `purge_ghosts_forgets_only_the_selected_ghosts`, `relink_ghost_rebakes_so_the_chosen_file_is_live_under_the_ghost_uid`, `a_changed_source_uid_for_a_known_root_is_detected` in `crates/soul-player-host/src/lib.rs`; `baked_loudness_follows_the_audio_key_across_a_rename` in `crates/soul-player-backend/src/library.rs`

## Context

Files vanish and libraries get rebuilt. Following [ADR 0013](0013-soulidx-durable-identity-and-remap.md)
and [ADR 0014](0014-persist-identity-before-publishing-a-bake.md): what happens to a track
whose file is gone, and to user data when a root's identity resets and core mints a new
`source_uid`? Deleting a missing track's data on sight punishes an unplugged drive; blindly
re-keying on a new `source_uid` attaches old data to the wrong songs.

## Decision

- **A vanished file becomes a ghost, not a deletion**: a tombstone keyed by its uid, listed in
  the Missing-files card, removed **only** by explicit user action (relink keeps the uid,
  forget drops it); a failed persist during either rolls back. The sole automatic purge is the
  organizer's own cross-root move, where it knows the exact `(src, dst)` pair.
- **On an identity reset, re-attach by content**: a changed `source_uid` for a known root (vs
  the host's `roots.toml`) emits `LibraryIdentityRebuilt` and re-attaches user data by
  `TrackRef`, then path, then the retag-stable `audio_key`. Old uids are never read as new ones.

## Consequences

- An unplugged drive or accidental identity reset does not destroy playlists, covers, or
  loudness; they heal back onto the right songs by content. Destructive forgetting is always a
  deliberate user action.
- A raw-filesystem cross-root move (no organizer hint) surfaces as a ghost to relink or forget
  plus a new track; guessing without a trustworthy hint could re-key onto the wrong file.
- Rejected: auto-purging missing tracks on scan loses data on a transient mount failure.
