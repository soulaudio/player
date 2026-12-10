# ADR 0001: The play queue is a snapshot, decoupled from playlists

- Status: Accepted
- Date: 2026-12-09 (recorded; the decision predates this record)
- Enforced by: `editing_a_playing_playlist_does_not_mutate_the_queue` and
  `removing_from_a_playing_playlist_does_not_mutate_the_queue` in
  `app/src/views/playlist_detail.rs`

## Context

When you start a playlist (or album, or any list), the player builds a queue from it.
A tempting "live context" model keeps the queue bound to its source, so editing the
playlist edits what is playing. The target audiophile audience rejects that: reordering
or pruning a playlist while a track from it plays should never reach in and reorder or
cut the current playback. The queue is a decision you made at play time.

## Decision

The play queue is a **snapshot** taken when playback starts, decoupled from the
playlist (or other source) it came from. Editing or removing tracks from a playlist you
are currently playing issues **no** queue or playback command. Tracks that later become
unavailable are greyed in the queue, not silently dropped or re-sequenced.

## Consequences

- Playlist edits are pure data edits; they never perturb playback. Predictable, which is
  the point.
- To hear an edited playlist you re-play it (a new snapshot). This is deliberate, not an
  omission.
- The two enforcing tests assert that the playlist-detail edit/remove paths send no
  `Command` to the queue while that playlist is the active source. Their failure messages
  cite "ADR 0001".
