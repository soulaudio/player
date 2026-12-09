# ADR 0018: AAC and HE-AAC are deliberately not decodable

- Status: Accepted
- Date: 2026-12-09 (recorded; the decision predates this record)
- Enforced by: `aac_files_are_not_imported_while_the_decoder_is_gated_off` in `crates/soul-player-host/tests/format_matrix_e2e.rs`

## Context

AAC / HE-AAC decoding is encumbered by the Via LA patent pool. Shipping an AAC decoder in a
distributed desktop binary carries licensing exposure the project will not take on. So the
decoder is gated off and AAC files are not imported at all, rather than imported and then
failing to play (a confusing dead end). This is a legal and product decision with a visible
consequence (no AAC playback), easy to accidentally reverse by flipping a core feature flag.

## Decision

AAC and HE-AAC are not decodable, and such files are not imported. The core decoder feature
that would enable AAC stays off in the shipped build, and the importer skips raw-ADTS `.aac`
files. An end-to-end test asserts an AAC fixture is not imported while the decoder is gated off,
so flipping the feature on (or importing AAC anyway) fails the suite. (AAC inside an `.m4a` is
indistinguishable from ALAC by name, so it is imported and then fails to decode; that narrow gap
is accepted rather than losing every ALAC file with it.)

## Consequences

- No patent-encumbered decoder ships in the binary, and users are not offered AAC tracks that
  cannot play: the format is simply absent rather than broken.
- AAC-only libraries are not playable; an accepted cost of the licensing position.
- Rejected: shipping the decoder (patent exposure) or importing AAC but failing at playback (a
  library full of un-playable entries is a worse experience than the format being absent).
