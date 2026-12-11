# ADR 0014: Persist identity before publishing a bake (crash-safe scans)

- Status: Accepted
- Date: 2026-12-09 (recorded; the decision predates this record)
- Enforced by: `a_failing_persister_keeps_old_bytes_and_leaves_the_journal`, `an_in_root_move_records_the_journal_then_truncates_and_keeps_the_uid` in `crates/soul-player-host/src/lib.rs`; `core_index_keeps_its_source_uid_across_a_restart` in `crates/soul-audio-server/src/index.rs`

## Context

A rescan bakes a new `.soulidx` carrying freshly minted uids (see [ADR 0013](0013-soulidx-durable-identity-and-remap.md)).
If a bake were made visible with uids never written to disk, a crash immediately after would
let the next scan hand those same uids to different files, corrupting every reference keyed on
them. The ordering around the durable write is itself an invariant.

## Decision

Identity-bearing writes are **durable** (atomic temp-file, fsync, rename, re-fsync, parent-dir
fsync on unix) via the injected `ScanStatePersister` port, with a strict ordering:

- **Persist identity before publishing the bake.** Only once the durable write returns `Ok`
  is the root's bake published. On failure the previously published bytes are held (empty if
  none) and `LibraryStateNotSaved` is emitted; a bake with unpersisted uids is never shown.
- **Truncate the move journal only after** `persist_identity` succeeds for that root. A crash
  between persist and truncate leaves stale journal lines the next scan reports as
  `journal_ignored` and skips; the window is safe both ways.
- **The server keeps its own durable identity**, so a restart reuses each root's `source_uid`
  (no "new library per restart").

## Consequences

- A crash mid-scan can lose at most the latest bake, never reassign a uid to a different file.
- The durable path (fsync/rename) is slower, so it is reserved for identity-bearing state;
  disposable scan metadata uses a cheaper best-effort write.
- Rejected: publish-then-persist-async opens exactly the crash window that reassigns uids.
