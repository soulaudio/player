# ADR 0004: No blocking media/file I/O on the UI thread in views

- Status: Accepted
- Date: 2026-12-09 (recorded; the decision predates this record)
- Enforced by: `no_blocking_media_or_file_io_on_the_ui_thread_in_views` in
  `app/src/arch_tests.rs`

## Context

A `view()` render rebuilds the whole element tree every commit, and a playback tick
re-runs it several times a second, once per visible tile. A single blocking cover/tag
read inside a view (`host.art` opens the audio file and extracts the embedded picture;
`host.side_bytes` / `side_thumb`; a raw file read/stat on a media path; a tag parse; the
synchronous `media.has_art` art probe) stalls first paint by up to a full embedded-cover
read **per tile**: on a first navigation frame over a USB drive that is dozens of
blocking reads before anything paints.

## Decision

No file under `app/src/views/**` may call a blocking media/file primitive on the render
path: `host.art(`, `host.side_bytes(`, `host.side_thumb(`, `.has_art(`, `File::open(`,
`fs::read(`, `fs::metadata(`, `.is_file(`, or `soul_audio_tags`. Media and texture
requests route through `crate::media` (`image` / `scan_image`), which returns the best
cached tier instantly and resolves the rest asynchronously on the worker pool.

## Consequences

- First paint is never gated on I/O; covers fill in progressively (see ADR 0005).
- `app/src/media/**` is not scanned (it is the one place that fetches bytes, on workers).
  `#[cfg(test)]` / `#[test]` regions are exempt (fixtures legitimately read files). A rare
  audited non-UI-thread read carries `// arch-allow:`.
- Textual guard with brace-matched test-region detection; human review is the backstop.
  The failure message lists offenders and cites this ADR.
