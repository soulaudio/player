# Architecture Decision Records

This directory records the architecture decisions that shape Soul Audio Player: the rules
that keep the codebase coherent as it grows, and *why* they hold. Each ADR is one
decision, numbered and dated.

Most ADRs are **enforced by an automated test** (a source-walking or structural
`#[test]`) that fails the build when the rule is broken. Each such test names its ADR
in its doc comment **and in its failure message**, so a violation points you straight
back here. The rule is: a decision worth an ADR is worth a test; a test that guards an
architectural boundary is worth an ADR. `architecture_decisions_are_all_recorded`
(in `app/src/arch_tests.rs`) keeps this directory and the enforcing tests in sync.
`crates/guardrail-tests/tests/adr.rs` is the coverage gate that runs on every push and PR:
line 3 of every ADR is a valid `- Status:` line, every ADR is in the index below and cited
by a test, ADRs from 0021 on have their own `crates/guardrail-tests/tests/adr_NNNN_<topic>.rs`,
and no test there is empty or ignored. See [docs/guardrails/adr.md](../guardrails/adr.md).

## Format

```
# ADR NNNN: <title>

- Status: Accepted | Superseded by ADR-NNNN | Deprecated
- Date: <when this record was written; the decision itself may predate it>
- Enforced by: <test fn(s) + file>, or "convention" when there is no test

## Context      what forces make this a real decision
## Decision     the rule, stated so a reader can tell compliance from violation
## Consequences the trade-offs, the sanctioned escape hatch, and how it is enforced
```

## Index

| ADR | Decision | Enforced by |
|-----|----------|-------------|
| [0001](0001-play-queue-is-a-snapshot.md) | The play queue is a snapshot, decoupled from playlists | `app/src/views/playlist_detail.rs` |
| [0002](0002-ui-head-is-visualization-only.md) | The UI head is visualization only; logic lives in the headless backend/core | `crates/soul-player-backend/tests/architecture.rs` |
| [0003](0003-one-image-decoder-in-media.md) | Exactly one image decoder, confined to `app/src/media` | `app/src/arch_tests.rs` |
| [0004](0004-no-blocking-io-in-views.md) | No blocking media/file I/O on the UI thread in views | `app/src/arch_tests.rs` |
| [0005](0005-covers-render-through-image-el.md) | All cover/artwork renders through the shared `image_el` component | `app/src/arch_tests.rs` |
| [0006](0006-keyboard-through-shortcut-table.md) | Keyboard actions route through the rebindable shortcut table | `app/src/arch_tests.rs` |
| [0007](0007-overlays-use-shared-themed-components.md) | Overlays (dropdowns, dialogs) use the shared themed components, not native OS chrome | `app/src/tests.rs` |
| [0008](0008-one-unified-track-row.md) | One unified `views::track_row` everywhere | `app/src/tests.rs` |
| [0009](0009-views-use-design-tokens.md) | Views use `ui::{space, radius, type_}` design tokens, never magic numbers | `app/src/tests.rs` |
| [0010](0010-responsive-only-through-viewport.md) | Responsive/mobile is decided only through `ui::Viewport` | `app/src/tests.rs` |
| [0011](0011-fade-collapse-in-reveal.md) | Fade + collapse animation math lives only in `views::reveal` | `app/src/views/reveal.rs` |
| [0012](0012-controls-are-labelled.md) | Every actionable control is labelled and interactively-roled (a11y) | `app/src/tests.rs` |
| [0013](0013-soulidx-durable-identity-and-remap.md) | Durable identity: the uid is the stable key, the TrackId is volatile; remap follows the song | `crates/soul-player-host/src/lib.rs` |
| [0014](0014-persist-identity-before-publishing-a-bake.md) | Persist identity before publishing a bake (crash-safe scans) | `crates/soul-player-host/src/lib.rs` |
| [0015](0015-ghost-lifecycle-and-content-reattach.md) | Ghosts are purged only on explicit action; data re-attaches by content on reset | `crates/soul-player-host/src/lib.rs` |
| [0016](0016-one-sanctioned-catalog-read-path.md) | One sanctioned catalog read path through `soul-audio-library` (no raw reader) | `app/src/arch_tests.rs` + `clippy.toml` |
| [0017](0017-layers-depend-downward-only.md) | Layers depend downward only (app to host to backend to core) | `crates/soul-player-backend/tests/architecture.rs` |
| [0018](0018-aac-is-deliberately-not-decodable.md) | AAC and HE-AAC are deliberately not decodable (patent) | `crates/soul-player-host/tests/format_matrix_e2e.rs` |
| [0019](0019-names-are-navigable-links.md) | Artist and album names are navigable links | `app/src/arch_tests.rs` |
| [0020](0020-device-ops-use-in-process-pure-rust-usb.md) | Device firmware operations run in-process over pure-Rust USB (no external toolchain) | `crates/soul-player-host/tests/architecture.rs` |
| [0021](0021-commits-and-pr-titles-follow-the-shared-convention.md) | Commits and PR titles follow the shared convention | `crates/guardrail-tests/tests/adr_0021_commit_convention.rs` |
| [0022](0022-agent-config-lives-in-the-repo.md) | Agent config lives in the repo | `crates/guardrail-tests/tests/adr_0022_agent_config.rs` |
| [0023](0023-size-limits-and-toolchain-pins-are-gates.md) | Size limits and the toolchain pins are gates | `crates/guardrail-tests/tests/adr_0023_size_and_toolchain.rs` |

Policy guards that fail the build but are not architecture boundaries (i18n string
completeness in `app/src/i18n_tests.rs`, release-mode perf-budget ratios in
`app/src/perf/`) are intentionally not ADRs; they enforce product policy, not structure.
