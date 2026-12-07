# soul-server admin, Phase C3: Users management page (implementation plan)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development. Steps use checkbox (`- [ ]`) syntax. Both tasks use the `frontend-design` skill for the UI, and visually verify with Playwright.

**Goal:** Replace the Users "coming soon" stub with a real management page: list users with their capabilities, add a user (role preset or custom capabilities), edit a user's capabilities, reset a password, and remove a user. Also land the two UX fixes the C2 final review deferred here.

**Architecture:** Pure frontend. Every action is an existing admin command (`user_list`, `user_add`, `user_passwd`, `user_set_caps`, `user_remove`) called through the C2 `apiCommand` client; no backend change. The server enforces all authorization and integrity guards (requires `users:manage`; first user forced to `[*]`; and grant-subset / self-target / target-subset / last-admin guards from the Phase B hardening); the UI surfaces the server's error message rather than reimplementing those rules, while disabling the one obviously-destructive self-action (removing yourself).

**Tech Stack:** React 19 + React Router 7 + TypeScript + Tailwind v4 (extends the C2 `admin-ui/` project); Vitest; Playwright (visual check).

## Global Constraints

- No em-dashes anywhere (`.ts`, `.tsx`, `.css`, `.md`, commit messages). Conventional Commits, no attribution.
- Frontend only, under `crates/soul-server/admin-ui/`. `npm run build` (tsc + vite) and `npm test` (vitest) must stay green; the CI `admin-ui` job runs both. No Rust changes.
- **Commit in the FOREGROUND and confirm `git log` HEAD advanced before reporting DONE.**
- Reuse the C2 primitives: `apiCommand<T>(body)` (`src/api.ts`), `useAuth()`/`can(cap)` (`src/auth.ts`), the `Capability`/`CommandOutput` types (`src/types.ts`), the brand theme tokens / Tailwind utilities (`src/theme.css`, including `--accent` / `--accent-foreground`, `bg-card`, `text-fg`, `border-border`, `text-text-secondary`, `text-danger`). Match the `AppLayout`/`Dashboard` visual language built in C2.
- The exact user-command wire contract (confirmed against the live `AdminCommand` enum; `{command}`-tagged request, `{output}`-tagged response):
  - `{"command":"user_list"}` -> `{"output":"users","users":[{"id":number,"name":string,"caps":Capability[]}]}`
  - `{"command":"user_add","name":string,"password":string,"caps":Capability[]}` -> `{"output":"user_created","id":number,"name":string,"caps":Capability[]}` (the FIRST user ever is forced to `["*"]` server-side regardless of `caps`; here the store already has users, so `caps` is honored)
  - `{"command":"user_set_caps","id":number,"caps":Capability[]}` -> `{"output":"done"}`
  - `{"command":"user_passwd","id":number,"new_password":string}` -> `{"output":"done"}`
  - `{"command":"user_remove","id":number}` -> `{"output":"done"}`
  - All require the `users:manage` capability. On a guard violation the server returns a 4xx with `{"error":"<message>"}` (e.g. a last-admin or self-target guard); the UI shows that message.
- Role presets (expand to capability sets on submit; nothing role-shaped is stored): `admin -> ["*"]`, `uploader -> ["stream","library:upload"]`, `member -> ["stream"]`. Offer these plus a custom multi-select over the five capabilities (`stream`, `library:upload`, `library:manage`, `users:manage`, `*`).

---

### Task 1: Users list page + routing fixes (C2 carry-overs)

**Files (under `crates/soul-server/admin-ui/`):**
- Create: `src/pages/Users.tsx` (read-only list for this task; mutations in Task 2)
- Modify: `src/main.tsx` (route `/users` -> `Users`; and land the index-route fix)
- Modify: `src/components/AppLayout.tsx` and `src/components/Nav.tsx` (dedupe the admin-caps mapping)
- Test: `src/pages/Users.test.tsx`, and update `src/components/AppLayout.test.tsx` if the admin-caps refactor changes it.

**Interfaces:**
- Consumes: `apiCommand`, `useAuth`/`can`, the `users` command output, the C2 `NAV_ENTRIES` structure.
- Produces: the `Users` page and a `firstPermittedPath(can)` helper reused by the index route; a single source of truth for the nav-to-capability mapping that Task 2 and later slices extend.

- [ ] **Step 1: Dedupe the admin-caps mapping (C2 carry-over #2)**

In C2, `AppLayout.tsx` has a parallel `ADMIN_CAPS` list and `Nav.tsx` has per-entry `caps`. Make `NAV_ENTRIES` (path, label, icon, `caps: Capability[]`) the single source. Derive:
- `hasAdminAccess(can) = NAV_ENTRIES.some(e => e.caps.some(can))` (replaces `ADMIN_CAPS.some(can)` in `AppLayout`).
- `firstPermittedPath(can): string` = the `path` of the first `NAV_ENTRIES` entry whose `caps.some(can)`, else `null`.
Export `NAV_ENTRIES` + both helpers from a small module (e.g. `src/nav.ts`) so `AppLayout`, `Nav`, and `main.tsx` all import the one definition. Keep the existing gate semantics identical (Dashboard `library:manage`; Users `users:manage`; Library `library:manage` or `library:upload`).

- [ ] **Step 2: Fix the index route (C2 carry-over #1)**

In `main.tsx`, the index (`/`) currently always renders `Dashboard`, so a `users:manage`-only admin lands on a 403 panel. Add an index element that redirects to `firstPermittedPath(can)` when the caller lacks `library:manage` (so a users-only admin lands on `/users`), and renders `Dashboard` when they have it. A small `IndexRedirect` component using `useAuth()` + `firstPermittedPath` + `<Navigate replace>` is fine; if no section is permitted, render the existing "no admin access" panel (consistent with `AppLayout`). Keep `Dashboard` as the landing for any `library:manage` holder.

- [ ] **Step 3: `Users.tsx` (read-only list)**

On mount, `apiCommand({command:"user_list"})` (typed to the `users` output). Render a table: columns for name, id, and capabilities (render caps as small chips/badges; show `*` as an "admin" badge in `--accent`). Explicit loading / error states (a 403 renders a clear message, not a crash, though `users:manage` is required to reach here). A header with a disabled-for-now "Add user" button (Task 2 wires it). Match the Dashboard's card/table visual language. Use `frontend-design`.

- [ ] **Step 4: Tests**

- `Users.test.tsx` (mock `apiCommand`): renders a user_list payload as rows with names and capability badges; the admin (`*`) badge shows; loading and error states render.
- Update `AppLayout.test.tsx` for the refactor (the cap-gated nav variants must still pass: `["*"]` all three, `["library:manage"]` Dashboard+Library, `["users:manage"]` Users only, `["stream"]` no-access panel). Add/adjust a test that `firstPermittedPath` returns `/users` for a `users:manage`-only caller and `/` (Dashboard) for a `library:manage` caller.

- [ ] **Step 5: Verify + commit**
```
cd crates/soul-server/admin-ui && npm run build && npm test
```
```bash
git add crates/soul-server/admin-ui/src
git commit -m "feat(server): admin UI users list and capability-aware landing route"
```

---

### Task 2: User mutations (add / edit caps / reset password / remove)

**Files (under `crates/soul-server/admin-ui/`):**
- Modify: `src/pages/Users.tsx` (wire the actions + row controls)
- Create: `src/components/Modal.tsx` (a small themed dialog primitive, if none exists)
- Create: `src/components/UserForm.tsx` (add/edit form: name, password, role preset + custom caps)
- Create: `src/components/ConfirmDialog.tsx` (remove / reset confirmation)
- Create: `src/components/CapabilityPicker.tsx` (role presets + the 5-capability multi-select)
- Test: `src/pages/Users.test.tsx` (extend), `src/components/UserForm.test.tsx`, `src/components/CapabilityPicker.test.tsx`

**Interfaces:**
- Consumes: `apiCommand` with the `user_add`/`user_set_caps`/`user_passwd`/`user_remove` bodies; `useAuth()` for the current user's id (to disable self-removal).
- Produces: the complete Users management UX.

- [ ] **Step 1: `CapabilityPicker.tsx`**

Role preset radio/segmented control (`admin`/`uploader`/`member`/`custom`) that expands to a capability set: `admin -> ["*"]`, `uploader -> ["stream","library:upload"]`, `member -> ["stream"]`. Selecting `custom` reveals checkboxes for the five capabilities. Picking a preset pre-checks the matching boxes; editing a box switches the control to `custom`. Emits the chosen `Capability[]`. (When `*` is checked, visually indicate it supersedes the others.)

- [ ] **Step 2: `UserForm.tsx` + `Modal.tsx`**

A themed modal (centered card on `--card`, overlay, Escape + overlay-click to close, focus trapped on the first field) hosting the form. Add mode: name + password + `CapabilityPicker`. Edit-caps mode: name shown read-only + `CapabilityPicker` pre-filled from the user's current caps (no password). Submit calls the right command (`user_add` or `user_set_caps`), shows a pending state, and on a 4xx shows the server's `{"error":...}` message inline (so last-admin / grant-subset guard messages surface). On success, closes and triggers a `user_list` refetch.

- [ ] **Step 3: `ConfirmDialog.tsx` + password reset**

- Remove: a confirm dialog ("Remove user <name>? This cannot be undone.") -> `user_remove`. Disable the remove control for the current user's own row (self-removal; read the current user id from `useAuth()`); rely on the server for the last-admin guard and surface its message if it 4xxs.
- Reset password: a small dialog with a new-password field -> `user_passwd`. On success, a confirmation toast/inline note.

- [ ] **Step 4: Wire `Users.tsx`**

Row actions (Edit caps, Reset password, Remove) + the header "Add user" button, each opening the relevant dialog. After any successful mutation, refetch `user_list`. Keep loading/error/empty states coherent. Surface guard errors from any command as a clear message (not a crash). Use `frontend-design` for the table + dialogs.

- [ ] **Step 5: Tests (vitest)**

- `CapabilityPicker.test.tsx`: presets expand to the exact cap sets; `custom` reveals checkboxes; editing a box flips to custom; emits the right `Capability[]`.
- `UserForm.test.tsx`: add-mode submit calls `apiCommand({command:"user_add", name, password, caps})` with the picked caps; a server 4xx renders the returned error message; edit-mode submit calls `user_set_caps` with the user id.
- `Users.test.tsx` (extend): clicking Remove on a row opens the confirm and calls `user_remove` with that id then refetches; the current user's own Remove is disabled; a `user_remove` 4xx (e.g. last-admin) shows the server message.

- [ ] **Step 6: Visual verification (Playwright against `vite dev`, route-stubbed)**

With the Playwright MCP + route interception stubbing `user_list` and the mutation commands: screenshot the Users table, the Add-user modal (with the CapabilityPicker), and a confirm dialog, in light and dark. Save under the scratchpad and reference paths in the report. Should-do, not blocking; document what was verified if the environment cannot run it. Stop the dev server after.

- [ ] **Step 7: Verify + commit**
```
cd crates/soul-server/admin-ui && npm run build && npm test
```
```bash
git add crates/soul-server/admin-ui/src
git commit -m "feat(server): admin UI user management (add, edit caps, reset password, remove)"
```

## Self-Review

- **Spec coverage:** realizes section 1/2's user management (add/list/remove/reset-password/set-caps) and the role presets, entirely over the existing commands; the capability model is enforced server-side, the UI mirrors it. Lands the two C2-deferred UX items (index route + admin-caps dedupe) in Task 1. Library (C4) and the desktop login (D) remain out of scope.
- **No placeholders:** each task names the exact commands, wire shapes, role-to-caps expansions, and which guard errors the UI surfaces vs which destructive self-action it disables.
- **Type consistency:** the `users` output and `user_add`/`user_set_caps`/`user_passwd`/`user_remove` bodies match the backend `AdminCommand`/`CommandOutput` serde shapes and the C2 `types.ts`; `Capability[]` uses the same five scope strings throughout; `firstPermittedPath`/`NAV_ENTRIES` are the single nav source consumed by `AppLayout`, `Nav`, and `main.tsx`.
- **Risk notes for the reviewer:** (1) do NOT reimplement the server's authorization/integrity guards in the client (last-admin, grant-subset, self/target-subset) beyond disabling self-removal, just surface the server message, or the UI and server can disagree; (2) the `CapabilityPicker`'s `*`-supersedes behavior and preset<->custom switching is the fiddly part, test it directly; (3) the index-route redirect must not loop (a no-admin caller gets the panel, not a redirect cycle).
