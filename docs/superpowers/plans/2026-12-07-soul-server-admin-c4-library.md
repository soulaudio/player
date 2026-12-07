# soul-server admin, Phase C4: Library management page (implementation plan)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development. Steps use checkbox (`- [ ]`) syntax. Both tasks use the `frontend-design` skill; the upload task visually verifies with Playwright.

**Goal:** Replace the Library "coming soon" stub with a working page: manage the server's library roots (list / add / remove), trigger a rescan, and upload audio files into a root with progress. Each section is capability-gated to match what the server enforces.

**Architecture:** Pure frontend. Roots and rescan are existing admin commands (`roots_list`, `roots_add`, `roots_remove`, `rescan`) called through the C2 `apiCommand` client and require `library:manage`. Upload is the one binary path: a `multipart/form-data` POST to `POST /admin/api/upload` (a new `api.ts` helper, since `apiCommand` is JSON-only), requiring `library:upload`, with per-file progress via `XMLHttpRequest`. Within the page, the roots/rescan section is gated on `library:manage` and the upload section on `library:upload`, so a user holding only one capability sees only the matching section. The server remains the authority (path validation, the 2 GiB cap, managed-root containment, traversal rejection); the UI surfaces its error messages.

**Tech Stack:** React 19 + React Router 7 + TypeScript + Tailwind v4 (extends the C3 `admin-ui/` project); Vitest; Playwright (visual check). Reuses the C3 `Modal`/`ConfirmDialog` primitives.

## Global Constraints

- No em-dashes anywhere (`.ts`, `.tsx`, `.css`, `.md`, commit messages). Conventional Commits, no attribution.
- Frontend only, under `crates/soul-server/admin-ui/`. `npm run build` + `npm test` must stay green; the CI `admin-ui` job runs both. No Rust changes. No new npm dependencies.
- **Commit in the FOREGROUND and confirm `git log` HEAD advanced before reporting DONE.**
- Reuse the C2/C3 primitives: `apiCommand<T>` / `ApiError` / `AuthRequiredError` (`src/api.ts`), `useAuth()`/`can` (`src/auth.ts`), `Capability`/`CommandOutput` types (`src/types.ts`), `Modal`/`ConfirmDialog` (`src/components/`), the `nav.ts` gating, and the brand theme tokens. Match the Dashboard/Users visual language.
- The exact wire contract (confirmed against the live backend):
  - Roots (require `library:manage`): `{"command":"roots_list"}` / `{"command":"roots_add","path":string}` / `{"command":"roots_remove","path":string}` all -> `{"output":"roots","roots":string[]}` (the current roots after the change). `roots_add` rejects a path that is not a readable directory (4xx `{"error":...}`); the server reseeds roots from config on first run and persists changes atomically.
  - Rescan (requires `library:manage`): `{"command":"rescan"}` -> `{"output":"rescanned","index_version":number}`.
  - Upload (requires `library:upload`): `POST /admin/api/upload`, `multipart/form-data` with field `file` (the audio file) and optional text field `root` (a managed root path; defaults to the first root). Success `200`: `{"output":"uploaded","path":string,"index_version":number|null}`. Errors: `413 {"error":"file too large"}` (over 2 GiB), `400 {"error":...}` (bad/again multipart, bad filename, unsupported extension, no file field, unexpected field), `403 {"error":"requires capability library:upload"}`, and a bare empty-body `401` when the bearer is missing/invalid.
- Capability scope strings: `stream`, `library:upload`, `library:manage`, `users:manage`, `*`.

---

### Task 1: Library page roots + rescan (library:manage section)

**Files (under `crates/soul-server/admin-ui/`):**
- Create: `src/pages/Library.tsx` (roots + rescan for this task; upload added in Task 2)
- Modify: `src/main.tsx` (route `/library` -> `Library`, replacing the ComingSoon stub)
- Test: `src/pages/Library.test.tsx`

**Interfaces:**
- Consumes: `apiCommand` with `roots_list`/`roots_add`/`roots_remove`/`rescan`; `can`; `Modal`/`ConfirmDialog`.
- Produces: the `Library` page shell with a cap-gated roots section that Task 2 adds the upload section to.

- [ ] **Step 1: `Library.tsx` roots section**

On mount, if `can("library:manage")`, `apiCommand({command:"roots_list"})` (typed to the `roots` output). Render a themed card listing the roots (monospace paths) with a "Remove" control per root (a `ConfirmDialog`: "Remove root <path>? Tracks under it leave the library on the next rescan."). An "Add root" control opens a small form (a single path input -> `roots_add`); on a 4xx (e.g. not a readable directory) show the server message inline. A "Rescan library" button -> `rescan`, pending state, surfaces the new `index_version`. After any roots mutation, refetch is implicit (the command returns the new roots, so set state from the response; after `rescan`, no roots change). If the caller lacks `library:manage`, render nothing for this section (Task 2's upload section may still show). Explicit loading / error / 403 states. Use `frontend-design`.

- [ ] **Step 2: route it**

In `main.tsx`, replace the `/library` ComingSoon with `<Library/>` (keep it under `RequireAuth`/`AppLayout`). The nav already gates Library on `library:manage` OR `library:upload` (from C3 `nav.ts`).

- [ ] **Step 3: Tests**

- `Library.test.tsx` (mock `apiCommand`): with `library:manage`, a `roots_list` payload renders the roots; Add root calls `roots_add` with the path and updates the list from the response; Remove opens a confirm and calls `roots_remove`; a `roots_add` 4xx shows the server message; Rescan calls `rescan` and surfaces `index_version`. With only `library:upload` (no `library:manage`), the roots/rescan section does NOT render (and does not fire `roots_list`).

- [ ] **Step 4: Verify + commit**
```
cd crates/soul-server/admin-ui && npm run build && npm test
```
```bash
git add crates/soul-server/admin-ui/src
git commit -m "feat(server): admin UI library roots management and rescan"
```

---

### Task 2: Upload dropzone (library:upload section)

**Files (under `crates/soul-server/admin-ui/`):**
- Modify: `src/api.ts` (add an `uploadFile` multipart helper + expose the refresh-retry so it can reuse it)
- Modify: `src/pages/Library.tsx` (add the upload section)
- Create: `src/components/UploadDropzone.tsx`
- Test: `src/api.test.ts` (extend), `src/components/UploadDropzone.test.tsx`

**Interfaces:**
- Consumes: the `/admin/api/upload` multipart contract; `can("library:upload")`; the roots list (for the target-root select, when the caller also has `library:manage`; otherwise the server defaults to the first root).
- Produces: the complete Library page.

- [ ] **Step 1: `api.ts` `uploadFile` helper**

`apiCommand` is JSON-only and `fetch` does not expose upload progress cross-browser, so add:
```ts
export interface UploadResult { path: string; index_version: number | null }
export function uploadFile(
  file: File,
  root: string | undefined,
  onProgress: (fraction: number) => void,
): Promise<UploadResult>
```
Implement with `XMLHttpRequest`: build `FormData` (append `root` first if provided, then `file`), `xhr.open("POST", "/admin/api/upload")`, set `Authorization: Bearer <access>`, wire `xhr.upload.onprogress` -> `onProgress(e.loaded/e.total)`. On `load`: `2xx` resolve the parsed `{path,index_version}`; `401` -> run the SAME single-flight refresh used by `authedFetch` (expose `tryRefresh()` from api.ts, or a `withRefreshRetry` wrapper) and retry the upload ONCE with the new token, else `clearTokens()` + reject `AuthRequiredError`; other non-2xx -> reject `ApiError(status, parsedErrorMessageOrFallback)` (tolerate an empty body). On `error`/`abort` reject a clear error. Do NOT buffer the file in JS (FormData streams it). Keep the single-flight refresh behavior intact (reuse, do not duplicate, the refresh promise).

- [ ] **Step 2: `UploadDropzone.tsx`**

A drag-and-drop zone (also a click-to-pick `<input type="file" accept="audio/*" multiple>`), themed with the brand tokens, with clear drag-over feedback. When the caller also has `library:manage`, a target-root `<select>` (from the roots list) above the zone; otherwise omit it (server defaults to the first root). For each dropped/picked file: a row with the filename, a progress bar driven by `uploadFile`'s `onProgress`, and a terminal state (success shows the stored path + the new `index_version` when present; error shows the server message, e.g. "file too large", "unsupported file type"). Upload files sequentially or with a small concurrency cap (<=2) to avoid saturating the link. A client-side note (not a hard block) if a file exceeds 2 GiB, since the server returns `413` regardless. Use `frontend-design`.

- [ ] **Step 3: Wire into `Library.tsx`**

Render the upload section when `can("library:upload")` (independently of the roots section's `library:manage` gate). After a successful upload, if the roots/rescan section is present, optionally refresh the server status is NOT this page's concern; the server rescans on upload, so just show the returned `index_version`. Keep the two sections visually coherent (two cards under the Library heading). A caller with both caps sees roots + rescan + upload; with only one, just that section; the AppLayout no-admin panel already covers neither.

- [ ] **Step 4: Tests**

- `api.test.ts` (extend; mock `XMLHttpRequest`): `uploadFile` posts `FormData` to `/admin/api/upload` with the bearer, reports progress, resolves on 200 with `{path,index_version}`; a 413 rejects with an `ApiError` carrying "file too large"; a 401 triggers one refresh then retries, and a failed refresh rejects `AuthRequiredError`.
- `UploadDropzone.test.tsx`: dropping a file shows a progress row and calls `uploadFile`; a success renders the stored path; an error (mock `uploadFile` reject with `ApiError(413,"file too large")`) renders that message; the target-root select appears only with `library:manage`.

- [ ] **Step 5: Visual verification (Playwright against `vite dev`, stubbed)**

Stub `/admin/api/upload` (and `roots_list`) via Playwright route interception; screenshot the Library page (roots card + upload dropzone), a mid-upload progress state, and an error (413) state, in light + dark. Save under the scratchpad (`task-c4-screenshots/`) and reference paths in the report. Should-do, not blocking; document what was verified if the environment cannot run it. Stop the dev server after.

- [ ] **Step 6: Verify + commit**
```
cd crates/soul-server/admin-ui && npm run build && npm test
```
```bash
git add crates/soul-server/admin-ui/src
git commit -m "feat(server): admin UI audio upload dropzone with progress"
```

## Self-Review

- **Spec coverage:** realizes section 1/5's library management (roots add/remove/list, rescan, upload) over the existing commands + the multipart upload endpoint; the capability model (section 2) is reflected by gating roots/rescan on `library:manage` and upload on `library:upload`, matching what the server enforces. Completes the control-plane pages; the desktop login restyle (Phase D) is the only remaining piece.
- **No placeholders:** each task names the exact commands/endpoint, field names (`file`/`root`), the XHR-for-progress rationale, the capability split, and which errors (413/400/403) the UI surfaces.
- **Type consistency:** `roots`/`rescanned`/`uploaded` outputs and the `roots_*`/`rescan` bodies match the backend serde shapes and `types.ts`; `uploadFile`'s `UploadResult` matches the `uploaded` output; `Capability` strings are consistent; the upload uses the same single-flight refresh as `authedFetch` (reused, not duplicated).
- **Risk notes for the reviewer:** (1) the upload MUST reuse `api.ts`'s single-flight refresh, not spin up a second refresh path (a duplicated refresh would double-rotate and invalidate the token); (2) `XMLHttpRequest` is the right tool for upload progress, confirm it is not buffering the file in memory (FormData with a File streams it); (3) the two capability sections are independent, confirm a `library:upload`-only user never fires `roots_list` (which would 403) and a `library:manage`-only user sees no dropzone; (4) do not re-implement the server's path/extension/size validation client-side beyond a soft size hint.
