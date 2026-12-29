# Testing

Setup, system libraries and the Nix shells: [docs/DEVELOP.md](../DEVELOP.md). Perf suite:
[docs/perf.md](../perf.md).

## Rules

1. New behaviour comes with a test. A bug fix comes with a test that failed before the fix.
   Audio bugs are hard to spot by eye and harder to spot by ear.
2. Name a test as a sentence about behaviour, snake_case:
   `editing_a_playing_playlist_does_not_mutate_the_queue`.
3. A test that guards an architectural boundary cites its ADR (`ADR NNNN`) in its doc comment
   and failure message ([adr.md](adr.md)).
4. No empty tests. Do not add `#[ignore]` to hide a failure; fix it or delete the test.
   Sanctioned `#[ignore]`: the perf benches (`cargo xtask perf`) and the Linux desktop-session
   E2E (`app/tests/linux_session_e2e.rs`), which need a display and a session bus.
5. Fixtures are small files under `testdata/`, `app/testdata/` or a crate's `tests/fixtures/`.
   Audio files are binary in `.gitattributes`; never let a fixture be line-ending-normalized.
6. Tests must not depend on a real music library. A test that needs one reads
   `SOUL_MEDIA_BENCH_LIB` and skips itself when it is unset.

## Where tests run

1. Root workspace (backend, server, guardrail-tests, xtask): `cargo test`.
2. Host: `cargo test --manifest-path crates/soul-player-host/Cargo.toml`.
3. UI head: `cd app && cargo test`. It needs a GPU or a software Vulkan adapter; headless Linux
   uses `xvfb-run -a cargo test`. The pre-push gate does not run these; CI does (`rune` jobs).
4. Admin UI (`crates/soul-audio-server/admin-ui`): `npm ci --ignore-scripts && npm run build &&
   npm test` (vitest). CI job `admin UI (build + test)`.
5. Guardrails: `cargo xtask commit-vectors` and the `cargo test -p guardrail-tests ...` line
   in [gates.md](gates.md).
6. Installer banner: `sh packaging/test-banner.sh` (CI job `installer banner`).

## Policy tests that are not ADRs

1. i18n completeness and "no hardcoded UI text": `app/src/i18n_tests.rs`. Every key in
   `app/locales/app.yml` has a value in every shipped locale; view text goes through `t!(...)`.
   The admin UI has the same pair in `src/i18n/`.
2. Perf budgets: `app/src/perf/`. Assert only runner-independent invariants or ratios; print
   wall-clock numbers with `perf!`, never gate on them (the 16 ms frame SLA is the one
   exception). Bench names: `bench_pr_*`, `bench_nightly_*`, `bench_real_*`.

## Stack size

1. `.cargo/config.toml` sets `RUST_MIN_STACK` to 16 MiB for `cargo test`: the core decoder
   enum is large and overflows libtest's default thread stack in debug builds.
