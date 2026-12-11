# ADR 0002: The UI head is visualization only; logic lives in the headless backend/core

- Status: Accepted
- Date: 2026-12-09 (recorded; the decision predates this record)
- Enforced by: `headless_service_has_no_gui_dependencies` in
  `crates/soul-player-backend/tests/architecture.rs`, the Cargo dependency graph, and the
  `deny.toml` / `deny.app.toml` bans (CI). See also `docs/ARCHITECTURE.md`.

## Context

Soul Audio Player is a desktop app today, but the goal is a reusable audio engine (a future
DAP / firmware head reads the same logic). If playback, queueing, library, scanning, and
media logic leak into the GUI layer, none of it is reusable off the desktop, and the GUI
framework becomes load-bearing for correctness.

## Decision

The dependency direction is **UI → host → backend → core**, one way. The UI head (`app`,
the Rune GPU front end) is **just visualization**: it renders state and sends intent. All
logic lives in `soul-player-backend` (headless) and `soul-audio-core`. The headless
backend must never depend, directly or transitively, on a GUI/windowing crate
(`rune`, `wgpu`, `winit`, `tauri`, `wry`, `tao`, `gtk`, `webkit2gtk`, …).

## Consequences

- Any logic that needs the GUI to be correct is in the wrong layer; it moves down into the
  backend or core.
- Enforced three ways so it cannot rot: the Cargo graph (backend simply does not list the
  GUI crates), `deny.toml` bans in CI, and `headless_service_has_no_gui_dependencies`,
  which fails with an "ARCHITECTURE VIOLATION" message naming the offending crate and this
  ADR. The forbidden list is kept in sync with `deny.toml [bans].deny`.
