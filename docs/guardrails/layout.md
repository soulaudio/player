# Layout: where code lives

Architecture and the layer diagram: [docs/ARCHITECTURE.md](../ARCHITECTURE.md).

## Layers (top depends on bottom only, ADR 0017)

1. `app/`: the Rune UI head (native GPU UI, nightly, its own workspace). It renders and drives
   `PlayerHandle`. No playback or library logic (ADR 0002). It is a library (`run()` in
   `src/main.rs`) with one thin entry per platform; the desktop one is `src/desktop_main.rs`.
2. `crates/soul-player-host/`: the waist. Picks the audio sink, owns the live library, fans
   backend events out, device (DAP) operations. Its own workspace (cpal lives here).
3. `crates/soul-player-backend/`: headless desktop logic (std): folder scan, actor lifecycle,
   cover resolution, `Command` / `Event`. Root workspace. No GUI crate (`deny.toml` bans).
4. `crates/soul-audio-server/`: the remote source server (index, auth, Range streaming). Uses
   the backend, skips the host. Its admin UI is the npm project in `admin-ui/`, embedded into
   the binary. Deploy module: `deploy/proxmox/`. See [docs/SERVER.md](../SERVER.md).
5. `soul-audio-core` (git dependency, `soulaudio/core`): decode, resample, DSP, queue, tags,
   `.soulidx`. Logic that could run on firmware belongs there, not here.

## Other directories

1. `xtask/`: repo automation (`cargo xtask ...`): gates, perf, admin UI build, commit checker.
   `crates/guardrail-tests/` (root workspace, empty library) holds the guardrail and ADR 0021+
   tests in `tests/`.
2. `crates/alloc-probe/`, `crates/soul-window-icon/`, `scripts/demo-library/dsdgen/`: small
   standalone workspaces (allocation probe, Win32 icon watcher, demo DSD generator).
3. `app/vendor/`: patched third-party crates, kept verbatim. Not ours to restyle or split.
4. `packaging/`: installers, Flatpak / Flathub, deb, install scripts and their tests.
5. `website/`: the download page (Astro) and its Terraform in `website/infrastructure/`.
6. `docs/`: `ARCHITECTURE.md`, `DEVELOP.md`, `SERVER.md`, `INSTALL.md`, `perf.md`, `adr/`,
   `guardrails/`. `docs/superpowers/` and `docs/ui-reference/` are internal notes, git-ignored.
7. `.github/workflows/`: `ci-*` checks, `cd-*` release and deploy, `pr-title.yml`;
   `.github/scripts/` holds the release helpers.
8. `scripts/`: repo scripts (em-dash check, gitleaks wrapper, demo library, E2E helpers);
   `scripts/guardrails/` holds the vendored agent-config checker.

## Rules

1. Put code in the lowest layer that can own it. A view that decides something is a leak.
2. New workspace or crate: add it to `WORKSPACES` in `xtask/src/gate.rs` (and its tests), to
   `docs/DEVELOP.md`, and to the CI jobs that must build it.
3. Keep files under 400 lines ([rust.md](rust.md), ADR 0023). Split by responsibility into a
   module directory (`views/settings/`, `views/home/`) rather than growing one file.
