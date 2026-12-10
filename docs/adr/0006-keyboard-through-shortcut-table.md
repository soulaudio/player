# ADR 0006: Keyboard actions route through the rebindable shortcut table

- Status: Accepted
- Date: 2026-12-09 (recorded; the decision predates this record)
- Enforced by: `keyboard_actions_route_through_the_shortcut_table` in `app/src/arch_tests.rs`

## Context

Shortcuts are user-rebindable (Settings -> Keyboard). If a key action is wired ad-hoc in
`handle_key` (`if key == 'x' { do_thing() }`), it is invisible to the rebinding table:
not listed, not rebindable, not conflict-checked. Settings -> Keyboard must be the single
source of truth for what every key does.

## Decision

Every key-triggered **action** in `fn handle_key` routes through
`s.shortcuts.action_for` -> `dispatch_shortcut`. A new action becomes a `ShortcutAction`
in `shortcuts.rs`, never an inline `Key::` match.

## Consequences

- All actions are listed, rebindable, and conflict-checked from one table.
- Sanctioned non-action exceptions carry `// arch-allow: <reason>`: keybind-capture
  cancel, modal Escape dismissal, the "/" search-focus, and the non-rebindable zoom chords.
- The guard scans the brace-balanced body of `handle_key` for `Key::` matches without the
  marker; its failure message names the offending lines and cites this ADR.
