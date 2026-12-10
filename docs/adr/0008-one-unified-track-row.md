# ADR 0008: One unified `views::track_row` everywhere

- Status: Accepted
- Date: 2026-12-09 (recorded; the decision predates this record)
- Enforced by: `track_rows_only_use_the_shared_component` in `app/src/tests.rs`

## Context

Track lists appear on many surfaces (library, album, artist, playlist, search, queue). If
each builds its own row, the look, the column layout, the hover/selection behaviour, and
especially the `⋯` / right-click track menu drift apart and must be fixed N times.

## Decision

Every track list builds its rows and header through `views::track_row`. No bespoke
`*track_row*` / `*track_header*` builder, no retired `detail_track_row` /
`detail_track_header`, and no hand-built `album-track-` row key (the shared component owns
its keys).

## Consequences

- One row implementation: identical look and behaviour everywhere, and the track `⋯` menu
  lives in exactly one place.
- A new list passes its data to `views::track_row` rather than laying out cells itself.
- The source-walking guard flags a reintroduced bespoke builder or row key; its failure
  message cites this ADR.
