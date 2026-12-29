# UI head (`app/`, Rune)

The UI is just visualization (ADR 0002). Each rule below is an ADR with a test; the full text is
in `docs/adr/`.

## Rules

1. A view renders state and calls `PlayerHandle`. Playback, library and metadata decisions live
   in the host, backend or core.
2. The play queue is a snapshot: editing a playlist never changes the queue (ADR 0001).
3. Image decoding happens only in `app/src/media` (ADR 0003). Covers render through the shared
   `image_el` component (ADR 0005).
4. No blocking media or file I/O on the UI thread in a view (ADR 0004). Load off-thread and
   show a skeleton or spinner.
5. Keyboard actions go through the rebindable shortcut table (ADR 0006).
6. Overlays (dropdowns, dialogs) use the shared themed components, not native OS chrome
   (ADR 0007).
7. One track row component, `views::track_row`, everywhere (ADR 0008).
8. Spacing, radius and type come from the `ui::{space, radius, type_}` design tokens, never
   magic numbers (ADR 0009).
9. Responsive and mobile layout is decided only through `ui::Viewport` (ADR 0010).
10. Fade and collapse animation math lives only in `views::reveal` (ADR 0011).
11. Every actionable control is labelled and has an interactive role (ADR 0012).
12. Artist and album names are navigable links (ADR 0019).
13. Every user-facing string is an i18n key (`t!("...")`, `app/locales/app.yml`) with a value
    in every shipped locale (`app/src/i18n_tests.rs`).

## Working on the UI

1. Build and run: `cd app && cargo build --release`. Headless screenshots:
   `--snap out.png --size 1440x900 --scene grid-playing --theme dark` ([docs/DEVELOP.md](../DEVELOP.md)).
2. The UI tests need a GPU or a software Vulkan adapter; CI runs them (`rune` jobs). Locally the
   pre-push gate only runs clippy for `app/`.
3. Perf: keep frames under 16 ms; check with `cargo xtask perf --tier pr` ([docs/perf.md](../perf.md)).
4. Prose in the UI follows the house style: no em dashes, except the allowed glyph uses listed in
   `scripts/check-em-dashes.sh`.

## Admin UI (`crates/soul-audio-server/admin-ui`)

1. React + Vite + TypeScript, embedded into the server binary at build time
   (`cargo xtask build-admin-ui`).
2. Same i18n rule: no hardcoded strings, every locale complete (vitest tests in `src/i18n/`).
3. `npm run build && npm test` must pass (CI job `admin UI (build + test)`).
