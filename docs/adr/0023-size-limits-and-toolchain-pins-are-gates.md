# ADR 0023: Size limits and the toolchain pins are gates

- Status: Accepted
- Date: 2026-12-29
- Enforced by: `adr_0023_code_files_fit_or_only_shrink`, `adr_0023_router_and_guardrail_docs_fit`, `adr_0023_the_rust_toolchains_are_pinned_exactly` and `adr_0023_node_is_pinned_for_the_npm_projects` in `crates/guardrail-tests/tests/adr_0023_size_and_toolchain.rs`

## Context

Long files are hard to review and hard for agents to read in one pass. A
floating toolchain lets CI's newer clippy flag lints that local builds never
saw (see `rust-toolchain.toml`), and a floating Node lets `npm ci` resolve
differently on two machines.

## Decision

1. A tracked code file (`.rs .py .sh .ps1 .toml .yml .yaml .ts .tsx .js .mjs
   .astro .css .tf .nix`) has max 400 lines. Exempt: generated files (first line
   starts with `// @generated`) and third-party code in `app/vendor/`.
2. `docs/guardrails/size-baseline.json` lists the files that were over the limit
   when this ADR landed, with their line count. A listed file may only shrink.
   When it fits, or is deleted, its entry must go.
3. `AGENTS.md` has max 40 lines; each `docs/guardrails/*.md` max 150.
4. `rust-toolchain.toml` pins an exact `X.Y.Z` stable; `app/rust-toolchain.toml`
   pins a dated `nightly-YYYY-MM-DD`. Workflows do not install or select another
   toolchain, except the RustSec / deny jobs, which run prebuilt binaries on
   `stable` (documented in `ci-security.yml`).
5. `.node-version` pins an exact Node; the npm projects (`website/`, the server
   admin UI) name it in `engines` and set `engine-strict=true`. The admin UI CI
   job reads `.node-version`.

## Consequences

- New code is split before it grows past 400 lines; old large files get no
  larger.
- A toolchain bump is one explicit change to a pin file.
- The release workflows still ask setup-node for major `22`; they get the
  newest 22.x, which satisfies `engines`.
- Rejected alternatives: a function-length lint only (does not keep files
  readable); exempting tests (they are read as often as code).
