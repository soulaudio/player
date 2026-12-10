# ADR 0009: Views use `ui::{space, radius, type_}` design tokens, never magic numbers

- Status: Accepted
- Date: 2026-12-09 (recorded; the decision predates this record)
- Enforced by: `views_use_design_tokens_for_spacing_radius_and_type` in `app/src/tests.rs`

## Context

Spacing, corner radius, and type make the app feel like one system only if they come from
one scale. Raw pixel literals scattered through views (`\.gap(8.0)`, `.radius(6.0)`,
`.font(TextStyle{..})`) drift off the 4 pt grid and type scale, and make a future density
mode (one multiplier) impossible to apply from a single place.

## Decision

Views use the `ui::` design tokens: `space::*` for gaps/padding, `radius::*` for corners,
`type_::*` for fonts. No bare pixel literal in `.gap/.padding/.px/.py/.pt/.pb/.pl/.pr(` or
`.radius(`, and `.font(` must reference a `type_::` token. Token-anchored composed values
(e.g. `space::SM + ICON`) are fine.

## Consequences

- Spacing/radius/type stay consistent app-wide and rescalable from one module.
- A genuinely one-off component dimension is a named local `const` (an element size, not a
  spacing token) per the layout guidance, not an inline literal in a token call.
- The source-walking guard flags pixel/`TextStyle` literals in those calls; its failure
  message cites this ADR.
