# ADR 0011: Fade + collapse animation math lives only in `views::reveal`

- Status: Accepted
- Date: 2026-12-09 (recorded; the decision predates this record)
- Enforced by: `fade_collapse_math_lives_only_in_the_reveal_module` in
  `app/src/views/reveal.rs`

## Context

"Fade out, then collapse the height" is a specific animation with easy-to-get-wrong timing
(the opacity ramp, the height factor, the per-tick delta). A second hand-rolled copy in
another view looks subtly different and desyncs from the shared one.

## Decision

The fade + collapse math lives only in `views::reveal`. No file under `views/` except
`reveal.rs` defines `fn height_factor`, `fn frame_delta`, or `fn tick(progress`; a new
fade-out-then-collapse effect reuses `reveal::{tick, opacity, height_factor}`.

## Consequences

- Exactly one implementation of the effect; it looks and times identically everywhere.
- The source-walking guard flags a re-implemented `height_factor` / `frame_delta` /
  `tick(progress` outside `reveal.rs`; its failure message cites this ADR.
