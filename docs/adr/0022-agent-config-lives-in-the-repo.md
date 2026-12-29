# ADR 0022: Agent config lives in the repo

- Status: Accepted
- Date: 2026-12-29
- Enforced by: `adr_0022_claude_md_routes_to_agents_md`, `adr_0022_settings_enable_only_lsp_plugins` and `adr_0022_the_vendored_checker_runs_in_hooks_and_ci` in `crates/guardrail-tests/tests/adr_0022_agent_config.rs`

## Context

Coding agents (Claude Code and others) work in this repo next to people. If
their instructions and settings live on one machine, every machine behaves
differently and a change skips review. Before this ADR, `.claude/` was
git-ignored as a whole.

## Decision

1. `CLAUDE.md` is exactly `@AGENTS.md`. `AGENTS.md` is a short router (max 40
   lines) to `docs/guardrails/*.md`.
2. `.claude/settings.json` holds only hooks, `env` without secrets, and LSP
   plugins. It enables `rust-analyzer-lsp@claude-plugins-official`.
3. Skills go in `.claude/skills/<name>/SKILL.md`; MCP servers in `.mcp.json`
   with secrets only as `${VAR}`. `.claude/requires.yaml` lists the programs and
   env vars the setup needs.
4. Personal overrides go in `.claude/settings.local.json`, which is git-ignored
   (as are local agent worktrees).
5. `scripts/guardrails/agent-config-check.py` (a vendored copy of the shared
   checker, never edited here) runs in pre-push and CI.

## Consequences

- Every clone gets the same agent setup; changes go through a PR.
- No marketplaces, no `enableAllProjectMcpServers`, no `bypassPermissions`.
- Rejected alternative: plugins for everything (not installed in unattended
  runs, and each clone needs its own setup).
