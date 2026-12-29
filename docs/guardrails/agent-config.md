# Agent config: skills, MCP servers, plugins, hooks

Decision: [ADR 0022](../adr/0022-agent-config-lives-in-the-repo.md). Everything a coding agent
needs is a file in this repo. A machine provides only programs and secrets.

## What lives where

1. `CLAUDE.md` is exactly `@AGENTS.md`. `AGENTS.md` routes to `docs/guardrails/*.md`.
2. Skills: `.claude/skills/<name>/SKILL.md`, with front matter `name` (= the directory name) and
   `description` (one sentence: what it does and when to use it). Today there are none.
3. Project subagents (optional): `.claude/agents/<name>.md`.
4. MCP servers: `.mcp.json` at the root. Today there is none.
5. Hooks and LSP plugins: `.claude/settings.json`. It enables only
   `rust-analyzer-lsp@claude-plugins-official` (the machine installs `rust-analyzer`). It has no
   Claude hooks; the git hooks are in `lefthook.yml` ([gates.md](gates.md)).
6. Machine needs: `.claude/requires.yaml` lists programs, env vars and capabilities.
7. Personal overrides: `.claude/settings.local.json`. It is git-ignored. Never commit it.
   Local agent worktrees (`.claude/worktrees/`) are git-ignored too.

## Rules

1. Secrets appear only as `${VAR}` (or `${VAR:-default}`) in `.mcp.json`. Never a literal token,
   key or `user:pass@` URL.
2. Every `.mcp.json` `command` is in `requires.yaml` `programs`. Every `${VAR}` without a default
   is in `requires.yaml` `env`.
3. `enabledPlugins` holds only `*-lsp@claude-plugins-official`. Anything else a plugin would
   give (skills, commands, MCP servers) is added as files.
4. Never add `extraKnownMarketplaces`, `enableAllProjectMcpServers` or `bypassPermissions`.
5. A hook in `.claude/settings.json` also runs in unattended agent runs. Keep it fast and safe.
6. No personal paths, hostnames or secrets in a skill, agent or hook. This repo is public.
7. Add a skill only when this repo really uses it: every skill description loads into every
   session.
8. A shared skill is vendored from the maintainers' shared skills repo with its `.source` file
   (`<repo>@<commit>`). Never edit a vendored copy in place; change the source and re-vendor.

## The check

1. `scripts/guardrails/agent-config-check.py` is a vendored copy of the maintainers' shared
   checker. Do not edit it here; re-copy it when the standard changes.
2. It runs in pre-push (`agent-config` in `lefthook.yml`) and in CI (`CI - Guardrails`).
3. Run it by hand: `python3 scripts/guardrails/agent-config-check.py .`
4. ADR 0022's test (`crates/guardrail-tests/tests/adr_0022_agent_config.rs`) also checks
   `CLAUDE.md`, the plugin list, the `.gitignore` entry and the wiring.
