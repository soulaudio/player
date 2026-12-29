# Naming

## Code

1. Crates: `soul-<role>` in kebab case (`soul-player-host`, `soul-audio-server`). The crate
   directory under `crates/` is the package name.
2. Rust items follow `rustfmt` / clippy defaults: `snake_case` functions and modules,
   `CamelCase` types, `SCREAMING_SNAKE_CASE` constants.
3. Views live in `app/src/views/<name>.rs` (or `views/<name>/mod.rs` when split). Shared UI
   pieces have one name each: `track_row`, `image_el`, `reveal`, `dropdown`, `dialog`.
4. User-facing strings are i18n keys in `app/locales/app.yml`, used through `t!("...")`.

## Tests and fixtures

1. Tests: a snake_case sentence about the behaviour
   (`removing_from_a_playing_playlist_does_not_mutate_the_queue`).
2. ADR tests from 0021 on: file `crates/guardrail-tests/tests/adr_NNNN_<topic>.rs`, functions `adr_NNNN_<what>`.
3. Perf benches: `bench_pr_<area>_<name>`, `bench_nightly_<area>_<name>`,
   `bench_real_<area>_<name>` ([docs/perf.md](../perf.md)).
4. Fixtures: describe the content (`cue-split/`, `Scans Demo/`, `arted.flac`), not the test.

## Files, branches, ADRs

1. ADR files: `docs/adr/NNNN-kebab-case-title.md`, the title states the decision.
2. Guardrail docs: `docs/guardrails/<topic>.md`, one topic each, max 150 lines.
3. Workflows: `ci-<topic>.yml` for checks, `cd-<target>.yml` for release and deploy.
4. Branches: `<type>/<slug>` (`fix/queue-skip`); maintainers may use `<key>-<n>-<slug>`.
5. Commit and PR title types and scopes: [workflow.md](workflow.md). Scopes name the area:
   `devices`, `metadata`, `covers`, `server`, `queue`, `release`, `ci`.

## CI secrets

1. GitHub Actions secrets are `SCREAMING_SNAKE_CASE` and referenced as
   `${{ secrets.NAME }}` only in the jobs that need them (release, deploy, Terraform).
