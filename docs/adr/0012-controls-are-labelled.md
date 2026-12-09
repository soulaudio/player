# ADR 0012: Every actionable control is labelled and interactively-roled (a11y)

- Status: Accepted
- Date: 2026-12-09 (recorded; the decision predates this record)
- Enforced by: `all_actionable_controls_are_labelled` in `app/src/tests.rs` (the a11y
  sweep over the `A11Y_SURFACES` scene registry)

## Context

Screen readers and keyboard navigation need every actionable element to expose an
accessible name and an interactive role. A dropped `.label()` / `.role()` / `.focusable()`
is invisible in the running UI but breaks accessibility, so it must fail the build.

## Decision

Across every registered surface, every actionable element exposes an accessible name and
an interactive role. New surfaces register an `A11Y_SURFACES` scene so the sweep audits
them.

## Consequences

- The sweep builds each registered scene and asserts every actionable element is labelled
  and roled; a dropped label fails with a per-control violation list citing this ADR.
- Known limit (convention, not fully enforced): the sweep audits *registered* surfaces, so
  a new view that is never registered is simply not swept. Registering a scene is a
  reviewed convention; there is no test that fails when a view lacks one. Tightening this
  into a coverage test (every top-level route has a scene) is a candidate follow-up.
