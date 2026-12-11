# ADR 0017: Layers depend downward only (app to host to backend to core)

- Status: Accepted
- Date: 2026-12-09 (recorded; the decision predates this record)
- Enforced by: `layers_depend_downward_only` in `crates/soul-player-backend/tests/architecture.rs`

## Context

The stack is layered and the dependency direction is the architecture (docs/ARCHITECTURE.md):
`app -> soul-player-host -> soul-player-backend -> soul-audio-core`, and
`soul-audio-server -> soul-player-backend -> soul-audio-core`. The server skips the host deliberately
(the host owns an audio sink; a server has none). [ADR 0002](0002-ui-head-is-visualization-only.md)
keeps the GUI out of the headless layers, but "the UI is visualization only" does not by itself
check the std-layer ordering: a new normal dependency from `soul-player-backend` onto
`soul-player-host`, or from `soul-audio-server` onto `soul-player-host`, is not a cycle and would
compile fine while quietly collapsing a layer boundary.

## Decision

The layers depend **downward only**, asserted against the resolved dependency graph
(`cargo metadata`): `soul-player-backend` takes no normal dependency on `soul-player-host` or
`soul-audio-server`, and `soul-audio-server` takes no normal dependency on `soul-player-host`. Dev and build
dependencies are exempt (a test-only edge is not a runtime layering violation). The `app -> host`
edge lives in a separate workspace and is enforced by compilation there.

## Consequences

- A reverse (upward) edge is a test failure naming this ADR, not an invisible erosion; each
  layer stays independently reusable (backend off the desktop, core on firmware, server sink-less).
- A direct normal edge is sufficient to check: a reverse edge cannot arise transitively without
  a direct one (that would be a cycle Cargo already rejects).
- Like ADR 0002 the test reads `cargo metadata` and skips (rather than failing spuriously) when
  that is unavailable offline; CI always has the graph.
