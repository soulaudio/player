# ADR 0007: Overlays use the shared themed components, not native OS chrome

- Status: Accepted
- Date: 2026-12-09 (recorded; the decision predates this record)
- Enforced by: `dropdowns_only_use_the_shared_component` in `app/src/tests.rs` (dropdowns,
  textually); the dialog half is a reviewed convention, see Consequences

## Context

The app has one deliberate visual language (its own palette, spacing, radius, type). A
native OS-styled picker or an ad-hoc hand-built dialog clashes with it and bypasses the
shared dismissal, anchoring, and modal behaviour. Pickers and dialogs recur across the
app; each must look and behave identically.

## Decision

Overlays go through the shared themed components:

- **Dropdowns / pickers** use `views::dropdown` (`trigger` + `panel`). No view uses rune's
  native `PopupMenu::picker` / `.picker(`. (A native right-click `popup_menu` context menu
  stays allowed; that is a different interaction.)
- **Dialogs / forms** use `views::dialog` (its heading + padding scaffold). No view
  hand-builds dialog chrome.

## Consequences

- Every picker and dialog shares one look, one dismissal model, and one anchoring/modal
  path. Theme changes propagate everywhere for free.
- **The dropdown half is textually enforced.** Rune's native picker (`PopupMenu::picker` /
  `.picker(`) is a unique API, so a source-walking guard bans it outright and cites this
  ADR in its failure message.
- **The dialog half is a reviewed convention, not a textual guard, and deliberately so.** A
  dialog is composed from the same primitives (`El::modal`, `type_::HEADING`, cards) as every
  other overlay in the app (the cover viewer, the scans gallery, the theme editor, the
  remote-health and sources popovers). There is no dialog-unique token to ban without
  false-positiving on all of those legitimate non-dialogs, and an allowlist would need
  churning for every new overlay. `views::dialog` (`scrim` + `card` + `heading` + `footer` +
  `field` / `labeled_field`) is the shared scaffold every real dialog is built from; its
  ergonomics (it is simply less code than hand-rolling the dim backdrop, centered card, and
  dismissal) plus code review are what keep dialogs uniform. If a future refactor gives
  dialogs a distinguishing marker, promote this half to a guard like the dropdown one.
