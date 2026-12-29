# Gates: hooks, CI, "done"

## Local hooks (`lefthook.yml`)

1. Install the `lefthook` binary, then run `lefthook install` once per clone. If your machine
   has a global `core.hooksPath` dispatcher that runs lefthook, do not run `lefthook install`.
2. The hooks call `cargo-deny`, `cargo-machete` (`cargo install --locked`), `python3`, and
   `gitleaks` if installed.
3. **pre-commit**, in order:
   1. `rustfmt --edition 2024` formats the staged Rust files and re-stages them (not dsdgen,
      which is edition 2021).
   2. `cargo xtask precommit`: `fmt --check` and `cargo-machete` across all workspaces, then
      `clippy -D warnings` for the workspaces with staged changes.
   3. `sh scripts/check-em-dashes.sh`: no em dashes in prose.
   4. `sh scripts/gitleaks-precommit.sh`: secret scan of the staged diff.
4. **commit-msg**: `cargo xtask check-commit-msg {1}` ([workflow.md](workflow.md)).
5. **pre-push**, in order:
   1. `cargo xtask verify`: the change-scoped gate (below).
   2. `cargo xtask commit-vectors`: the commit checker vs the 53 shared cases.
   3. `cargo test -p guardrail-tests --test adr --test adr_0021_commit_convention --test
      adr_0022_agent_config --test adr_0023_size_and_toolchain`: ADR coverage, the per-ADR
      tests, size limits, toolchain pins.
   4. `python3 scripts/guardrails/agent-config-check.py .` ([agent-config.md](agent-config.md)).
6. Never skip a hook (`--no-verify`). Fix the cause.

## The build gates (`xtask/src/gate.rs`)

1. The repo has six cargo workspaces: root (backend, server, guardrail-tests, xtask), `app`,
   `crates/soul-player-host`, `crates/alloc-probe`, `crates/soul-window-icon`,
   `scripts/demo-library/dsdgen`. The gate maps each changed file to its workspace.
2. `cargo xtask verify` always runs `fmt --check`, `cargo-machete` and offline `cargo-deny`
   (bans, licenses, sources). Then:
   1. only docs changed (`*.md`, `docs/`, `LICENSE`): nothing more;
   2. some workspaces changed: clippy + tests for those (app: clippy only, its UI tests need a
      GPU), plus the backend `architecture` test always;
   3. a repo-infra file changed (`Cargo.*`, `rust-toolchain.toml`, `deny*.toml`,
      `lefthook.yml`, `clippy.toml`, `.github/`, `xtask/`, `.cargo/`): `cargo xtask ci`.
3. `cargo xtask ci`: fmt, machete, deny, clippy for every workspace, tests for all but `app`.
4. `cargo xtask perf --tier pr --local`: the perf suite ([testing.md](testing.md)).

## CI (GitHub Actions)

1. `CI - Main`: `rust (service + host)` on Linux + Windows (+ macOS on `main`), the `rune` jobs
   (native UI head, Windows build, Wayland session E2E, perf PR tier), `admin UI (build +
   test)`, `prose style`, `installer banner`. Docs-only changes skip the heavy jobs.
   `CI success` is the one gate job over all of them.
2. `CI - Guardrails`: commit vectors, PR commits or landed `main` headers, ADR + size +
   toolchain tests, agent-config check. Runs on docs-only changes too.
3. `PR - Title` / `conventional + clean`: the PR title.
4. `CI - Quality`: jscpd duplication on `*.rs` (threshold in `.jscpd.json`, ratcheted).
5. `CI - Security`: `cargo audit`, `cargo-deny`, gitleaks, npm audit of the admin UI, SBOM.
6. `CI - Actions lockfile`: every action ref is pinned in `.github/workflows/actions.lock`.
   After you add or change an action, run `gh actions-lock` and commit the lockfile.
7. `CI - Infrastructure` and `CI - Server infra`: Terraform for the website and the server
   deploy module, only when those paths change.
8. `cd-*.yml` release, package and deploy. Do not edit or trigger them for normal work.

## Done means

1. `cargo xtask verify` passes locally, or you say which part you left to CI and why.
2. The new behaviour has a test; a bug fix has a test that failed before the fix
   ([testing.md](testing.md)).
3. Every required check on the PR is green.
4. Docs, ADRs and `docs/ARCHITECTURE.md` match the change.
