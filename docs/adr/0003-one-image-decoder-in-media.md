# ADR 0003: Exactly one image decoder, confined to `app/src/media`

- Status: Accepted
- Date: 2026-12-09 (recorded; the decision predates this record)
- Enforced by: `image_decode_is_confined_to_the_media_module` in `app/src/arch_tests.rs`

## Context

Image decoding (covers, artwork, scan side-images) is expensive, security-sensitive
(untrusted files), and must be centralised so caching, worker-thread scheduling, format
support, and the progressive-load pipeline all live in one place. A second decode entry
point anywhere else re-introduces an unscheduled blocking decode and a parallel code path
that drifts.

## Decision

All image decode flows through `app/src/media`. No decode entry point
(`image::open`, `image::load_from_memory`, `ImageReader`, `imageops::thumbnail`,
`jxl::`, `jxl_image_rs_integration`, `rune::ImageCache`), and no aliased or glob
`use image` / `use jxl` import that would let a renamed call dodge the literal check,
may appear outside `app/src/media/**`.

## Consequences

- One decoder to optimise, cache, and secure. New media surfaces request bytes from
  `crate::media`, never decode themselves.
- The guard is textual (not full symbol resolution): a determined author could reach a
  decoder through dynamic dispatch, so human review stays the backstop. In practice it
  makes the single-decoder rule hard to break by accident and loud to break on purpose.
- Escape hatch: an audited `// arch-allow:` on the line (the crop export encode, the
  systray one-shot icon, a test decoding a pipeline's own output). Whole `#![cfg(test)]`
  files (benchmarks, this guard's own token list) are not scanned. The failure message
  lists offenders and cites this ADR.
