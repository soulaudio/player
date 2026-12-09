# ADR 0005: All cover/artwork renders through the shared `image_el` component

- Status: Accepted
- Date: 2026-12-09 (recorded; the decision predates this record)
- Enforced by: `all_cover_rendering_goes_through_the_shared_media_component` in
  `app/src/arch_tests.rs`

## Context

Every cover and artwork surface wants the same behaviour: a ThumbHash blur backing shown
instantly, the decoded tier dissolving in when it lands, never the bare background, plus
shared caching. If each surface paints its own GPU image, that progressive-load + cache
logic is re-derived per surface and drifts; some covers flash, some do not.

## Decision

Every cover/artwork paint goes through the one shared component
`views::player::image_el`. No view paints a GPU image surface directly
(`.pixels_fit(`, `.surface(`).

## Consequences

- The progressive-load and caching behaviour is universal and defined in exactly one
  place; new surfaces get it for free.
- Genuinely non-cover surfaces (the decorative grain, the scans gallery's own path, the
  live crop preview) opt out with an audited `// arch-allow:` on the line.
- Textual guard; the failure message lists the direct `pixels_fit`/`surface` offenders,
  tells the author to route through `image_el`, and cites this ADR.
