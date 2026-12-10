# ADR 0016: One sanctioned catalog read path through soul-audio-library

- Status: Accepted
- Date: 2026-12-09 (recorded; the decision predates this record)
- Enforced by: `catalog_read_path_is_fenced_in_clippy_config` in `app/src/arch_tests.rs`, which asserts the `disallowed-types` / `disallowed-methods` fences in `clippy.toml` are present (clippy -D warnings applies them)

## Context

Reading and rescanning a `.soulidx` library carries the durable identity, ghost lifecycle, and
remap machinery of ADRs [0013](0013-soulidx-durable-identity-and-remap.md),
[0014](0014-persist-identity-before-publishing-a-bake.md), and
[0015](0015-ghost-lifecycle-and-content-reattach.md). Exactly one seam gets all of that right:
`Repository<MultiCatalog>` plus the scan unit of work, surfaced through `soul-audio-library`. A
raw `soul_audio_index::IndexReader`, a hand-rolled `soul_audio_repository::CachedSource`, or a
bare `MultiCatalog::new` would re-introduce divergent catalog state and bypass those guarantees.

## Decision

App and desktop code reaches the catalog only through `soul-audio-library`, never a raw or
hand-rolled reader. This is fenced in `clippy.toml` (`disallowed-types`:
`soul_audio_index::IndexReader`, `soul_audio_repository::CachedSource`; `disallowed-methods`:
`soul_audio_multicatalog::MultiCatalog::new`, raw `soul_audio_import::purge_ghosts` / `relink`),
each with a reason. `cargo clippy -- -D warnings` turns a bypass into a build failure, and a
guard test asserts the fences stay present so they cannot be quietly deleted.

## Consequences

- One place to reason about catalog state, identity, and ghosts; a second reader cannot silently
  diverge. The fences are enforced at every clippy run and themselves guarded by a test.
- The fences are name-based: a brand-new raw-reader type must be added to the list. The test
  guards against the list being deleted, not a newly-invented bypass; review backstops that.
