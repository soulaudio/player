# ADR 0010: Responsive/mobile is decided only through `ui::Viewport`

- Status: Accepted
- Date: 2026-12-09 (recorded; the decision predates this record)
- Enforced by: `mobile_is_only_decided_through_the_viewport` in `app/src/tests.rs`

## Context

Responsive layout must be one concept across the whole app, not a scatter of ad-hoc width
checks. A stray `if width < 640.0` in some view silently defines a second, un-tracked
breakpoint that drifts from the real one and is invisible to anyone reasoning about
responsiveness.

## Decision

The single breakpoint `breakpoint::MOBILE` (640.0) is read only in `app/src/ui.rs`, by
`Viewport::from_width`. Views ask `vp.is_mobile()` / the `LayoutMode`. No bespoke
`MOBILE_BREAKPOINT` const and no hand-rolled `< 640` / `> 640` width comparison anywhere
outside `ui.rs`.

## Consequences

- One breakpoint, one reader; responsiveness is reasoned about in one place and the whole
  app (not just the sidebar) obeys it.
- The source-walking guard scans `src/**/*.rs` for bespoke breakpoint reads/comparisons
  outside `ui.rs`; its failure message cites this ADR.
