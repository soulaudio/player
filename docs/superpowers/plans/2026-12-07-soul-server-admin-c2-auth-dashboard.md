# soul-server admin, Phase C2: web auth + API client + app chrome + Dashboard (implementation plan)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development. Steps use checkbox (`- [ ]`) syntax. The two frontend tasks (T2, T3) MUST also use the `frontend-design` skill for the visual work.

**Goal:** Make the admin UI usable: a first-party login endpoint, a typed API client that carries the token and silently refreshes, a themed login page, an authenticated app shell with capability-gated navigation, and a read-only Dashboard showing server status and live `/v0` metrics with a Rescan action.

**Architecture:** The browser SPA is first-party and same-origin, so it authenticates by POSTing credentials to a new `POST /admin/api/login` (NOT the desktop app's loopback OAuth redirect flow, which stays untouched). That endpoint reuses the existing credential verification, refresh-token issuance, token minting, and login throttle. The SPA keeps the access and refresh tokens in memory (per spec D8), attaches the access token as a bearer on every `/admin/api/*` call, and on a 401 tries one refresh (via the existing `POST /token` `grant_type=refresh_token`) then retries, else redirects to the SPA login route. Navigation is gated on the capabilities carried in the token's `scope`; the server still enforces per-command caps (built in Phase B1), so the gating is UX only. The Dashboard reads the existing `status` command.

**Tech Stack:** Rust `axum` 0.7 (one new handler); React 19 + React Router 7 + TypeScript + Tailwind v4 (extends the C1 `admin-ui/` project); Vitest.

## Global Constraints

- Edition 2024; `#![deny(missing_docs)]` on the soul-server lib. No em-dashes anywhere (`.rs`, `.ts`, `.tsx`, `.css`, `.md`, commit messages: the `prose` CI job and the pre-commit + commit-msg hooks reject them). Conventional Commits, no attribution trailers.
- Rust build/test: `CARGO_TARGET_DIR=E:/soul-target`; host clippy: `E:/soul-target-host`. **Verify the host workspace clippy before push** (adding a route does not change a host-facing signature, but confirm). Do NOT touch `verify` / `Signer::verify`.
- Frontend: node 22, npm, from `crates/soul-server/admin-ui`. `npm run build` (tsc + vite) and `npm test` (vitest) must stay green; the CI `admin-ui` job runs both.
- **Commit in the FOREGROUND and confirm `git log` HEAD advanced before reporting DONE** (do not delegate the commit to a background build that outlives the turn).
- The exact backend wire contract the SPA speaks (confirmed against the live code):
  - `POST /admin/api/login` request: JSON `{ "username": string, "password": string }`. Success `200`: `{ "access_token", "token_type": "Bearer", "expires_in": number, "refresh_token", "scope": string }` (`scope` is space-delimited capability strings). `401` `{ "error": "unauthorized" }` on bad credentials; `429` `{ "error": "throttled" }` when rate-limited.
  - Refresh: `POST /token`, `application/x-www-form-urlencoded`, body `grant_type=refresh_token&refresh_token=<rt>`. Success `200`: same `TokenSuccess` JSON shape (new rotated `refresh_token`). `400` `{ "error": "invalid_grant" }` when the refresh token is expired/unknown.
  - Admin commands: `POST /admin/api/command`, JSON `{ "command": "<snake>", ... }`, bearer auth. Success `200` is `{ "output": "<snake>", ... }`; errors are `{ "error": "<msg>" }` with status 400/403/404/409/500; a missing/invalid bearer is a BARE `401` with an EMPTY body (from the Authed extractor), so the client must treat "401 with no JSON" as auth failure.
  - `status` command: `{ "command": "status" }` -> `{ "output": "status", "version": string, "user_count": number, "root_count": number | null, "metrics": { "uptime_secs", "v0_requests", "bytes_served" } | null }`. `rescan`: `{ "command": "rescan" }` -> `{ "output": "rescanned", "index_version": number }`. Both require the `library:manage` capability.
- Capability scope strings: `stream`, `library:upload`, `library:manage`, `users:manage`, `*` (where `*` grants everything).

---

### Task 1: `POST /admin/api/login` (backend)

**Files:**
- Modify: `crates/soul-server/src/proto/native.rs` (the `login` handler + route + a small 429 JSON helper if needed)
- Test: `crates/soul-server/tests/http.rs`

**Interfaces:**
- Consumes (all confirmed present): `AppState` fields `services`/`signer`/`access_ttl`/`throttle`; `state.verify_credentials(&str, &str) -> Option<UserId>` (via `Deref` to `AppServices`); `state.issue_refresh(user, now) -> anyhow::Result<String>`; the free fn `mint_token_pair(state: &AppState, user: UserId, refresh_token: String, now: u64) -> Response`; `state.throttle.{allowed,record_failure,clear}(ip: IpAddr, now: u64)`; the `ConnectInfo<SocketAddr>` extractor (wired via `into_make_service_with_connect_info`); `now_unix()`; `command_error_response(&CommandError)`.
- Produces: the `/admin/api/login` route the SPA calls.

- [ ] **Step 1: Write the failing http tests (`tests/http.rs`)**

Mirror the existing admin http tests' harness (use `test_router()` and the seeded users / request helpers exactly as the file already does; the status/roots tests show the pattern). Add:
- `login_with_valid_credentials_returns_a_token_pair`: POST `/admin/api/login` with a seeded admin's `{username,password}` as JSON -> `200`; body has non-empty `access_token`, `token_type == "Bearer"`, non-empty `refresh_token`, and a `scope` containing the user's caps (the first user is `*`). Then prove the token works: call `POST /admin/api/command {"command":"status"}` with `Authorization: Bearer <access_token>` -> `200`.
- `login_with_bad_password_is_401`: wrong password -> `401`, body `{"error":"unauthorized"}`, and NO token fields present.
- `login_with_unknown_user_is_401`: unknown username -> `401` (indistinguishable from bad password by design).
- `login_rejects_non_json_or_missing_fields_as_400`: a body missing `password` -> `400` (axum's `Json` extractor rejection; assert the status, the body shape is axum's default).

Run: `CARGO_TARGET_DIR=E:/soul-target cargo test -p soul-server login` -> FAIL (no route).

Note on the throttle (429) test: the throttle keys on the peer `IpAddr` from `ConnectInfo`, which `oneshot(Request)` in the existing test harness does not populate (there is no connection). If the harness cannot inject a `ConnectInfo`, do NOT force a brittle 429 http test; instead cover the throttle wiring by a direct unit test of the handler's throttle branch if one is cleanly extractable, or state in the report that the 429 path is covered by inspection (the same `state.throttle.allowed` gate the OAuth `/authorize` POST uses, applied identically). Do not fabricate a passing-but-meaningless test.

- [ ] **Step 2: Implement the `login` handler (`native.rs`)**

Model it after the `token` handler's `authorization_code` branch (verify, issue refresh, mint pair), with the `authorize_post` throttle gate. Add near the other `/admin/api` handlers:

```rust
/// The JSON body of `POST /admin/api/login`.
#[derive(serde::Deserialize)]
struct LoginParams {
    /// The login name.
    username: String,
    /// The password.
    password: String,
}

/// `POST /admin/api/login`: first-party, same-origin credential login for the
/// web admin UI. Verifies the username/password and mints the same token pair
/// as `/token`, so the SPA holds a normal bearer token whose scope is the
/// user's capabilities. The desktop client keeps using the OAuth loopback
/// flow; this endpoint is the web UI's equivalent and is rate-limited by the
/// same per-IP throttle as `/authorize`.
async fn login(
    State(state): State<AppState>,
    connect: Option<ConnectInfo<SocketAddr>>,
    Json(params): Json<LoginParams>,
) -> Response {
    let now = now_unix();
    let peer_ip = connect.map(|ConnectInfo(addr)| addr.ip());

    if let Some(ip) = peer_ip
        && !state.throttle.allowed(ip, now)
    {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({ "error": "throttled" })),
        )
            .into_response();
    }

    let verify_state = state.clone();
    let username = params.username.clone();
    let password = params.password.clone();
    let verified =
        tokio::task::spawn_blocking(move || verify_state.verify_credentials(&username, &password))
            .await
            .ok()
            .flatten();

    let Some(user) = verified else {
        if let Some(ip) = peer_ip {
            state.throttle.record_failure(ip, now);
        }
        return command_error_response(&CommandError::Unauthorized);
    };

    if let Some(ip) = peer_ip {
        state.throttle.clear(ip);
    }

    let refresh_token = match state.issue_refresh(user, now) {
        Ok(token) => token,
        Err(_) => return command_error_response(&CommandError::Other(anyhow::anyhow!("refresh issue failed"))),
    };
    mint_token_pair(&state, user, refresh_token, now)
}
```
Notes: `command_error_response(&CommandError::Unauthorized)` yields `401 {"error":"unauthorized"}` (confirmed). Confirm `CommandError` is in scope in native.rs (it already is, used by `admin_command`/`upload`). Keep the `if let ... && ...` let-chain style consistent with `authorize_post` (edition 2024 allows it; if clippy objects, match the exact form `authorize_post` uses).

- [ ] **Step 3: Register the route (`native.rs` `router`)**

Add alongside the other `/admin/api` routes, before `.fallback(...)`:
```rust
        .route("/admin/api/login", post(login))
```

- [ ] **Step 4: Verify**
```
CARGO_TARGET_DIR=E:/soul-target cargo test -p soul-server
CARGO_TARGET_DIR=E:/soul-target cargo clippy -p soul-server --all-targets -- -D warnings
CARGO_TARGET_DIR=E:/soul-target-host cargo clippy --manifest-path crates/soul-player-host/Cargo.toml --all-targets -- -D warnings
cargo fmt -p soul-server
```
All green; the new login tests pass.

- [ ] **Step 5: Commit**
```bash
git add crates/soul-server/src/proto/native.rs crates/soul-server/tests/http.rs
git commit -m "feat(server): first-party POST /admin/api/login for the web admin UI"
```

---

### Task 2: API client + auth + themed login page (frontend)

**REQUIRED SKILL: use `frontend-design` for the login page visual.**

**Files (all under `crates/soul-server/admin-ui/`):**
- Create: `src/api.ts` (typed fetch client + token store + 401/refresh)
- Create: `src/auth.ts` (login/logout/refresh + capability helpers)
- Create: `src/types.ts` (wire types mirroring the backend contract)
- Create: `src/pages/Login.tsx`
- Create: `src/components/RequireAuth.tsx` (protected-route wrapper)
- Modify: `src/main.tsx` (routes: `/login` public, everything else behind `RequireAuth`)
- Modify: `src/App.tsx` (becomes the authenticated shell root, or is replaced by a layout in T3; for T2 keep it minimal behind RequireAuth)
- Test: `src/api.test.ts`, `src/pages/Login.test.tsx`

**Interfaces:**
- Consumes: the Task 1 `/admin/api/login` contract and the refresh/command contracts in Global Constraints.
- Produces: `apiCommand<T>(body)` (typed command caller), `login(username,password)`, `logout()`, `useAuth()` / a capability predicate `can(cap)`, consumed by T3's chrome and Dashboard.

- [ ] **Step 1: `src/types.ts`** (mirror the wire contract exactly)

```ts
export type Capability =
  | "stream"
  | "library:upload"
  | "library:manage"
  | "users:manage"
  | "*";

export interface TokenPair {
  access_token: string;
  token_type: "Bearer";
  expires_in: number;
  refresh_token: string;
  scope: string;
}

export interface MetricsSnapshot {
  uptime_secs: number;
  v0_requests: number;
  bytes_served: number;
}

// Discriminated on the `output` tag the server stamps.
export type CommandOutput =
  | { output: "status"; version: string; user_count: number; root_count: number | null; metrics: MetricsSnapshot | null }
  | { output: "rescanned"; index_version: number }
  | { output: "roots"; roots: string[] }
  | { output: "users"; users: { id: number; name: string; caps: Capability[] }[] }
  | { output: "user_created"; id: number; name: string; caps: Capability[] }
  | { output: "uploaded"; path: string; index_version: number | null }
  | { output: "done" };
```

- [ ] **Step 2: `src/api.ts`** (token store in memory + bearer + 401/refresh)

Key behaviors (write complete code; this is the spec):
- Module-level in-memory `tokens: TokenPair | null` (per D8, not persisted). A `setTokens`/`clearTokens`/`getAccessToken`.
- `authedFetch(path, init)`: set `Authorization: Bearer <access>` if present; `await fetch`; if `res.status === 401`, call `tryRefresh()`; on success retry the request ONCE with the new token; if refresh fails, `clearTokens()` and signal a redirect to `/admin/login` (throw a typed `AuthRequiredError`).
- `tryRefresh()`: if no refresh token, return false; POST `/token` with `new URLSearchParams({ grant_type: "refresh_token", refresh_token })` and header `Content-Type: application/x-www-form-urlencoded`; on `200` store the new pair and return true; else `clearTokens()` and return false. Guard against concurrent refreshes with a shared in-flight promise so parallel 401s refresh once.
- `apiCommand<T extends CommandOutput>(body): Promise<T>`: `authedFetch("/admin/api/command", { method: "POST", headers: {"Content-Type":"application/json"}, body: JSON.stringify(body) })`; on non-ok, parse `{error}` if JSON present (empty body on bare 401) and throw a typed `ApiError { status, message }`; else return the parsed JSON as `T`.
- All URLs are same-origin absolute (`/admin/api/...`, `/token`), matching the server mounts (NOT base-prefixed beyond what the paths already are).

- [ ] **Step 3: `src/auth.ts`** (login/logout + capability helpers)

- `login(username, password)`: POST `/admin/api/login` JSON; on `200` store the pair, parse `scope` into a `Set<Capability>`; on `401` throw `ApiError` with a friendly "Incorrect username or password."; on `429` throw with "Too many attempts, try again shortly."
- `logout()`: `clearTokens()`, clear caps, redirect to `/admin/login`.
- `can(cap: Capability): boolean`: true if the stored caps include `*` or the exact `cap`. Export the current caps via a small subscribable store or React context so `RequireAuth` and the nav can read them. A minimal `useAuth()` hook returning `{ isAuthed, caps, can }` is fine (back it with `useSyncExternalStore` over the module store, or a React context provider mounted at the router root).

- [ ] **Step 4: `src/pages/Login.tsx`** (themed, uses `frontend-design`)

A centered card on `--bg`, brand wordmark, username/password fields, submit button in `--accent`, error text in `--danger`. On submit call `auth.login(...)`; on success navigate to the post-login landing (`/` -> Dashboard); on error show the message. Use the theme tokens / Tailwind utilities from C1's `theme.css` (`bg-card`, `text-fg`, `border-border`, etc.) so it matches the product. Honor reduced width (mobile) gracefully. Engage the `frontend-design` skill for the visual quality bar.

- [ ] **Step 5: `src/components/RequireAuth.tsx` + routing (`main.tsx`)**

- `RequireAuth`: if not authed (no access token in memory), `<Navigate to="/login" replace />`; else render `<Outlet/>` (or children). Because tokens are in-memory only (D8), a full page reload lands unauthenticated -> login; this is the accepted v1 behavior.
- `main.tsx`: `createBrowserRouter([{ path: "/login", element: <Login/> }, { element: <RequireAuth/>, children: [ /* authed routes, T3 adds the layout + Dashboard */ { path: "/", element: <App/> } ] }], { basename: "/admin" })`.

- [ ] **Step 6: Tests**

- `src/api.test.ts` (vitest, mock `fetch`): (a) `authedFetch` attaches the bearer; (b) a 401 then a successful refresh retries once and succeeds; (c) a 401 with a failing refresh clears tokens and throws `AuthRequiredError`; (d) concurrent 401s trigger exactly one refresh (assert `fetch` to `/token` called once).
- `src/pages/Login.test.tsx`: renders the form; a failed login shows the error message; a successful login calls the navigate. Mock `auth.login`.

- [ ] **Step 7: Verify + commit**
```
cd crates/soul-server/admin-ui && npm run build && npm test
```
```bash
git add crates/soul-server/admin-ui/src
git commit -m "feat(server): admin UI auth (login, token refresh, API client, protected routes)"
```

---

### Task 3: Authenticated app chrome + Dashboard (frontend)

**REQUIRED SKILL: use `frontend-design` for the layout + Dashboard; visually verify with Playwright against `vite dev` (see Step 5).**

**Files (all under `crates/soul-server/admin-ui/`):**
- Create: `src/components/AppLayout.tsx` (sidebar/nav + header + sign-out + `<Outlet/>`)
- Create: `src/pages/Dashboard.tsx` (status + metrics cards + Rescan)
- Create: `src/components/Nav.tsx` (capability-gated nav items) [or fold into AppLayout]
- Modify: `src/main.tsx` (wrap authed routes in `AppLayout`; `/` -> Dashboard; add placeholder routes `/users`, `/library` that render a "coming soon" panel so the nav is live)
- Test: `src/pages/Dashboard.test.tsx`, `src/components/AppLayout.test.tsx`

**Interfaces:**
- Consumes: T2's `apiCommand`, `useAuth`/`can`, `logout`.
- Produces: the authenticated shell C3 (Users) and C4 (Library) slot their pages into (they replace the placeholder routes).

- [ ] **Step 1: `AppLayout.tsx` + `Nav.tsx`**

A persistent left nav (Dashboard, Users, Library) with the active route highlighted (`--accent`), a header showing the product name and a sign-out button, and `<Outlet/>` for the page. Nav items are capability-gated via `can(...)`: Dashboard needs `library:manage` (it reads `status`); Users needs `users:manage`; Library needs `library:manage` or `library:upload`. A user whose token lacks every admin cap (e.g. a `stream`-only user who logged in) sees a friendly "You do not have admin access" panel instead of an empty shell. Use C1 theme tokens; responsive (the nav collapses acceptably at narrow widths). Engage `frontend-design`.

- [ ] **Step 2: `Dashboard.tsx`**

On mount, `apiCommand({ command: "status" })` (typed to the `status` output). Render cards: server version, user count, root count (or "n/a" when null), and when `metrics` is present, uptime (formatted h/m/s), `/v0` request count, and bytes served (human-readable, e.g. MiB/GiB). A "Rescan library" button calls `apiCommand({ command: "rescan" })`, shows a pending state, and on success surfaces the new `index_version` (a toast or inline note) then refetches status. Handle the `ApiError` 403 case (a user with `stream` only should not reach here, but if the command 403s, show a clear message, not a crash). Loading and error states are explicit.

- [ ] **Step 3: routing (`main.tsx`)**

Nest `AppLayout` under `RequireAuth`; children `{ index: true, element: <Dashboard/> }`, `{ path: "users", element: <ComingSoon title="Users"/> }`, `{ path: "library", element: <ComingSoon title="Library"/> }`. A tiny local `ComingSoon` placeholder component is fine (C3/C4 replace them).

- [ ] **Step 4: Tests (vitest)**

- `Dashboard.test.tsx`: mock `apiCommand` to resolve a `status` payload (with and without `metrics`); assert the version, counts, and (when present) the metric values render; assert the Rescan button calls `apiCommand({command:"rescan"})` and reflects the result. Assert a 403 from `apiCommand` renders the error state, not a throw.
- `AppLayout.test.tsx`: with caps `["*"]` all three nav items render; with `["library:manage"]` only Dashboard + Library (not Users); with `["stream"]` the "no admin access" panel shows. Sign-out calls `logout`.

- [ ] **Step 5: Visual verification (Playwright against `vite dev`)**

Run `npm run dev` (Vite dev server; it serves the SPA at `/admin` with no backend needed for a static render). Using the Playwright MCP, load `http://localhost:5173/admin/login`, screenshot the login page, and confirm it is themed (brand card, accent button, legible in light and dark via the OS theme or a forced `data-theme`). For the Dashboard, since it needs data, either (a) stand up a local soul-server with a seeded admin + a root and log in for a true end-to-end shot, or (b) if that is too heavy, add a short-lived dev-only mock (e.g. a `?mock=1` that stubs `apiCommand`) OR screenshot the Dashboard with the network stubbed via Playwright's route interception. Capture both light and dark. Attach the screenshots/paths in the report. This is a should-do quality gate, not a blocking test; if the backend cannot be stood up in the environment, document what was verified via the dev server + route-stub and proceed.

- [ ] **Step 6: Verify + commit**
```
cd crates/soul-server/admin-ui && npm run build && npm test
```
```bash
git add crates/soul-server/admin-ui/src
git commit -m "feat(server): admin UI shell with capability-gated nav and a status dashboard"
```

## Self-Review

- **Spec coverage:** the web-auth correction (spec Addendum 2026-12-06) is Task 1 + T2's client/refresh; the Dashboard (status + metrics) is section 5's "Dashboard" page; capability-gated nav realizes the section 2 capability model in the UI (server still enforces). The login page here is the WEB SPA login (section 7's server-rendered `/authorize` page is the DESKTOP login, restyled separately in Phase D). Users (C3) and Library (C4) are deliberately out of scope, stubbed as live nav targets.
- **No placeholders:** Task 1's handler is complete; the frontend steps specify the exact behaviors and wire shapes. Where an environment constraint may bite (the 429 http test needing ConnectInfo; Playwright needing a backend), the plan names the concrete fallback rather than hand-waving.
- **Type consistency:** `types.ts` mirrors the server's `{output: "..."}`-tagged `CommandOutput` and the `TokenSuccess` shape exactly; `Capability` strings match the server scopes; `apiCommand` returns the discriminated union; the login/refresh contracts match the backend handler and the existing `/token` refresh branch verbatim.
- **Risk notes for the reviewer:** (1) the in-memory-token / reload-logs-out behavior is intentional per D8, not a bug; (2) the client must treat a bare empty-body 401 as auth failure (the Authed extractor returns no JSON); (3) the single-flight refresh guard matters (parallel 401s must refresh once); (4) login succeeds for ANY valid user (caps gate actions, not login) and the chrome must degrade gracefully for a no-admin-cap token.
