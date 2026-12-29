# AGENTS.md

**Soul Audio Player** is the desktop music player of Soul Audio: a native Rune UI head (`app/`,
pinned nightly) over a headless host and backend, plus `soul-audio-server` (remote library
server with an embedded admin UI). The audio engine is `soulaudio/core`. All Rust, no `unsafe`.
Public repo (Apache-2.0). Overview: `README.md`; architecture: `docs/ARCHITECTURE.md`.

- YOU MUST READ `docs/guardrails/workflow.md` when you start work, branch, write a commit
  message, or open or merge a PR.
- YOU MUST READ `docs/guardrails/gates.md` when you commit, push, change `lefthook.yml`,
  `xtask/src/gate.rs` or a workflow, or claim work done.
- YOU MUST READ `docs/guardrails/layout.md` when you look for where code lives, or add, move or
  rename a crate, workspace, module or directory.
- YOU MUST READ `docs/guardrails/naming.md` when you name a crate, file, test, bench, fixture,
  branch or ADR.
- YOU MUST READ `docs/guardrails/rust.md` when you write or review Rust, add a dependency, or
  touch a `rust-toolchain.toml`, `Cargo.toml`, `clippy.toml`, `deny*.toml` or `.node-version`.
- YOU MUST READ `docs/guardrails/ui.md` when you touch `app/` (views, theme, i18n strings) or
  the server admin UI.
- YOU MUST READ `docs/guardrails/testing.md` when you write or fix a test, add a fixture or a
  bench, or fix a bug.
- YOU MUST READ `docs/guardrails/adr.md` when you add, change or supersede an ADR, or write an
  architecture test.
- YOU MUST READ `docs/guardrails/agent-config.md` when you add a skill, MCP server, plugin or
  hook, or touch `.claude/`.

ADRs: before an architecture change, read `docs/ARCHITECTURE.md` and the relevant
`docs/adr/NNNN-*.md`. Every ADR is enforced by a test that cites `ADR NNNN` (from ADR 0021
on: `crates/guardrail-tests/tests/adr_NNNN_<topic>.rs`); adding or changing an ADR means adding
or changing its test in the same change. `cargo test -p guardrail-tests --test adr` is the
coverage gate.
