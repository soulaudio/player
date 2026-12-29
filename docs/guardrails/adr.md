# ADRs and architecture tests

Full contract: [docs/adr/README.md](../adr/README.md). Architecture: `docs/ARCHITECTURE.md`.

## Before you change architecture

1. Read `docs/ARCHITECTURE.md` (layers, enforcement table, identity invariants) and the
   relevant `docs/adr/*.md`.
2. The rule of thumb: the UI is just visualization; logic lives in the backend, host or core
   ([ADR 0002](../adr/0002-ui-head-is-visualization-only.md)).
3. A change to a layer boundary, the catalog read path or the `.soulidx` identity rules
   changes the ADR, `docs/ARCHITECTURE.md` and the enforcing test in the same PR.

## Writing an ADR

1. File: `docs/adr/NNNN-kebab-case-title.md`, next free number.
2. Line 1: `# ADR NNNN: Title`. Line 2: blank. **Line 3: `- Status: Proposed | Accepted |
   Deprecated | Superseded by ADR-MMMM`.** Then `- Date:` and `- Enforced by:`.
3. Sections: Context, Decision, Consequences (trade-offs, the sanctioned escape hatch, how it
   is enforced).
4. `Enforced by` names the test function(s) and file.
5. Add the ADR to the index table in `docs/adr/README.md` in the same change.
6. Superseding keeps the old file; set its status to `Superseded by ADR-MMMM`.
7. A decision worth an ADR is worth a test; a test that guards an architectural boundary is
   worth an ADR. Product policy (i18n completeness, perf budgets) is not an ADR.

## Testing an ADR

1. Every ADR is enforced by a test, added or changed in the same change as the ADR.
2. Every enforcing test's failure message cites `ADR NNNN`, so a failure points at the reason.
3. ADRs 0001-0020 keep their tests where the code is: `app/src/arch_tests.rs`,
   `app/src/tests.rs`, `app/src/views/*.rs`, `crates/soul-player-backend/tests/architecture.rs`,
   `crates/soul-player-host/src/lib.rs` and `crates/soul-player-host/tests/*.rs`.
4. From ADR 0021 on, each ADR has its own file
   `crates/guardrail-tests/tests/adr_NNNN_<topic>.rs`, with test names starting `adr_NNNN_`.
5. The coverage gate is `crates/guardrail-tests/tests/adr.rs` (stable, root workspace, every
   push). It fails when:
   1. line 3 of an ADR is not a valid Status line;
   2. the README index misses an ADR or links a missing file;
   3. no test file cites `ADR NNNN` for an ADR;
   4. an ADR from 0021 on has no `crates/guardrail-tests/tests/adr_NNNN_*.rs`;
   5. a test in `crates/guardrail-tests/tests/` is empty or `#[ignore]`d.
6. `architecture_decisions_are_all_recorded` (`app/src/arch_tests.rs`) checks citations and
   the index inside the app head too.
7. Run the guardrail subset: see [gates.md](gates.md). The app tests: `cd app && cargo test`.

## Current ADRs

See the index in [docs/adr/README.md](../adr/README.md). 0001-0020 shape the code (queue
snapshot, UI is visualization, one image decoder, no blocking I/O in views, shared UI
components and design tokens, durable identity, one catalog read path, downward layers, no
AAC, pure-Rust USB). 0021 commit convention, 0022 agent config, 0023 size limits and toolchain
pins.
