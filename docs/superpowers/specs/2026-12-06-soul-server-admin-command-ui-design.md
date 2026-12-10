# soul-server admin: command layer + capabilities + web UI (design)

**Status:** approved in conversation 2026-12-06 (decisions below).
**Repo:** `soul-player-ng` only (`crates/soul-server` + new `crates/soul-server/admin-ui`). No core change.
**Branch:** `feat/soul-server-admin` (suggested; this doc is written on `feat/remote-track-source-tooltip` and should move to its own branch before implementation).
**Motivation:** today `soul-server` is a read-only streaming backend whose only admin surface is a
`soul-server user add` CLI subcommand, whose library is scanned once at startup (no upload, no rescan),
and whose only HTML is a bare OAuth login form. This design makes it a self-hostable control plane: a lean
web UI for operators, a capability model for multi-user futures, and an architecture where every action is
a command reachable identically from the CLI and the web.

## Decisions (from the brainstorm)

| # | Question | Decision |
|---|---|---|
| D1 | v1 action scope | **Full control plane:** user mgmt (add/list/remove/reset-password/set-caps), audio upload, library rescan, roots add/remove/list, status + metrics. |
| D2 | Admin authorization | **Capability model, fully enforced in v1.** Per-user `caps: Vec<Capability>`; roles are presets, not stored; first user gets `*`. Enforced via OAuth token scopes. |
| D3 | Theme | **Reuse the Soul Audio Day/Night brand palette** (ported from `app/rune/src/theme.rs`) as CSS variables, shared by the app and the login page. |
| D4 | Frontend delivery | **Embed the Vite `dist/` in the binary** and serve at `/admin` (single binary + single container; reverse-proxy friendly). Research-backed: matches Rauthy/Atuin/Navidrome/Miniflux/Gitea. |
| D5 | Web auth | SUPERSEDED (see Addendum 2026-12-06 at the end). Original: reuse the existing OAuth 2.1 / PKCE server, SPA as a public client, themed `/authorize` serves both. Corrected: a first-party `POST /admin/api/login` for the web UI (the existing redirect flow is loopback + single-client, built for the desktop app, so a browser SPA cannot use it). |
| D6 | Roots storage | Managed JSON store owned by the command layer, seeded from `config.toml` on first run (user-authored TOML left untouched). |
| D7 | UI localisation | **English-only for v1** (i18n deferred; the desktop app's rust-i18n stack is not shared here). |
| D8 | Web token storage | **In-memory access token, redirect-to-login on 401** for v1; httpOnly-cookie refresh is a documented hardening follow-up (see §11). |

## Architecture

One **command layer** at the centre; two thin adapters dispatch into identical commands.

```
                 ┌──────────── AdminCommand (enum) ────────────┐
   clap argv ──► │ UserAdd · UserList · UserRemove · UserPasswd │ ◄── JSON / multipart
  (operator)     │ UserSetCaps · Upload · Rescan · Status       │     (bearer token)
                 │ RootsList · RootsAdd · RootsRemove · Metrics │
                 └──────────────────────────────────────────────┘
                        │ required_cap()        │ run(self, &Ctx)
                        ▼                        ▼
             capability check              Ctx: &Services, &RootsStore, &Metrics, signer
        (CLI = implicit `*`; HTTP = token scopes)
```

The command is **auth-agnostic and UI-agnostic**. Each adapter supplies I/O (argv/text vs JSON/multipart)
and the trust model. Adding a command once makes it reachable from both the CLI and the web.

## 1. The command layer (`src/command/`)

A single enum carrying **both** clap and serde derives, so CLI argv and HTTP JSON both parse into it:

```rust
#[derive(clap::Subcommand, serde::Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum AdminCommand {
    UserAdd { name: String, caps: Vec<Capability> },
    UserList,
    UserRemove { id: UserId },
    UserPasswd { id: UserId, new_password: String },
    UserSetCaps { id: UserId, caps: Vec<Capability> },
    Upload { path: PathBuf, root: Option<PathBuf> }, // HTTP spools multipart → temp path
    Rescan,
    Status,
    RootsList,
    RootsAdd { path: PathBuf },
    RootsRemove { path: PathBuf },
    Metrics,
}

pub struct Ctx<'a> {
    pub services: &'a AppServices, // index (ArcSwap), media, users
    pub roots: &'a RootsStore,
    pub metrics: &'a Metrics,
}

impl AdminCommand {
    pub fn required_cap(&self) -> Capability { /* match: see §2 table */ }
    pub fn run(self, ctx: &Ctx) -> Result<CommandOutput, CommandError> { /* match */ }
}
```

`CommandOutput` is one `#[derive(Serialize)]` enum (variant per command: `Users(Vec<UserView>)`,
`Status(StatusView)`, `Uploaded { track_count, index_version }`, `Ok`, …). The CLI renders it to text;
HTTP serialises it to JSON. Commands live in focused submodules (`users.rs`, `library.rs`, `status.rs`)
re-exported from `command/mod.rs`; `run`/`required_cap` are the only cross-cutting match arms.

**Upload is the one binary exception.** The HTTP adapter receives `multipart/form-data`, streams each part
to a temp file under the OS temp dir, validates it (extension in the core-supported set; reject empty/oversize),
then constructs `Upload { path: <temp>, root }`. The CLI passes a real path. `run` is then identical: move the
file into the target root (default: the first root; an explicit `root` selects another), fsync, then rescan that
root and hot-swap the index. On any failure after the move, the partial file is removed.

## 2. Capabilities (fully enforced)

```rust
#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability { Stream, LibraryUpload, LibraryManage, UsersManage, All }
// future: PlaylistsShare
```

Scope strings (used verbatim as OAuth scopes): `stream`, `library:upload`, `library:manage`,
`users:manage`, `*`.

| Command | `required_cap()` |
|---|---|
| `Status`, `Metrics`, `RootsList` | `LibraryManage` (operational/library reads) |
| `UserList`, `UserAdd`, `UserRemove`, `UserPasswd`, `UserSetCaps` | `UsersManage` |
| `Upload` | `LibraryUpload` |
| `Rescan`, `RootsAdd`, `RootsRemove` | `LibraryManage` |
| `/v0` streaming + index (existing) | `Stream` |

A token holding `*` satisfies every check. The user record gains one field:

```rust
UserRec { id, name, pass_hash, caps: Vec<Capability>, /* subsonic_secret stays */ }
```

**Roles are presets only**, expanded at grant time (CLI `--role admin|uploader|member`, UI dropdown):
`admin → [All]`, `uploader → [Stream, LibraryUpload]`, `member → [Stream]`. Nothing role-shaped is stored.
The **first** `UserAdd` on an empty store is forced to `[All]` regardless of requested caps.

**Enforcement:**
- **HTTP**: a shared `authorize(required: Capability, token_scopes: &[Capability])` gate runs before `run`;
  missing → `CommandError::Forbidden` → `403`. The existing `/v0` bearer extractor additionally requires `Stream`.
- **CLI**: the local operator is implicitly `*` (it already holds the store file and signing key). "Every
  command is doable via CLI" means the operator can do anything; capabilities gate *token* callers.

**Migration** (existing `users.json` predates `caps`): `#[serde(default)]` on `caps`; on `FileUsers::open`,
a record with empty caps defaults to `[Stream]`, then `ensure_admin()` grants `[All]` to the lowest-id user
if no user has `All`, so an upgraded deployment is never locked out.

**Token minting:** `/token` stamps the user's caps into the JWT `scope` claim (space-delimited). `Signer::verify`
returns the scopes alongside `sub`. `/authorize` grants the intersection of requested scopes and the user's caps
(absent a `scope` param, grants all the user's caps).

## 3. Runtime mutability (new)

The server is start-time-frozen today; three pieces become live:

- **Index hot-swap.** Wrap the catalog in `arc_swap::ArcSwap<CoreIndex>`. `Rescan`/`Upload` rebuild via
  `CoreIndex::scan(roots)` (prefer core's `scan_incremental` where available) and `store()` the new value
  atomically; `/v0/index` and `ping` read `load()`. `index_version` increments so clients' `If-None-Match`
  triggers a refetch. Readers never block writers.
- **Roots store (`src/roots.rs`).** `RootsStore` over a JSON file next to `users.json`, seeded from
  `config.toml`'s `roots` on first run. `add`/`remove`/`list`; `add`/`remove` persist atomically (temp +
  rename, mirroring `FileUsers::persist`) and then trigger a rescan. `config.toml` is read-only after seeding.
- **Metrics (`src/metrics.rs`).** `struct Metrics { started: Instant, bytes_served: AtomicU64,
  requests: AtomicU64, ... }`, incremented in the `/v0` track/index handlers; `Status`/`Metrics` read snapshots.

## 4. HTTP admin adapter (`src/proto/admin.rs`)

- Router nested under `/admin/api`, built from `AppState`, registered **before** the SPA fallback.
- **One command endpoint** (truest to "every action goes through a command"): `POST /admin/api/command`
  takes the internally-tagged `AdminCommand` JSON body and executes it. **Upload is the sole exception**:
  `POST /admin/api/upload` (multipart), because a binary body can't ride in JSON; the handler spools to a temp
  file and constructs the `Upload` variant. No per-resource route sprawl; the enum is the single wire + execution
  surface, matching the CLI exactly.
- Every handler: extract bearer → verify → scopes; parse into the command; `authorize(cmd.required_cap(),
  scopes)`; `cmd.run(&ctx)`; serialise `CommandOutput` to JSON or map `CommandError` to status.
- Static UI mount (see §5) is the router's `fallback`.

## 5. Frontend (`crates/soul-server/admin-ui/`)

- **Stack:** Vite + React + TypeScript; Tailwind v4 (CSS-first: `@import "tailwindcss"` + `@theme`);
  React Router with `basename: "/admin"`. Data via a ~30-line typed `fetch` wrapper (attaches bearer,
  centralises 401 → login). TanStack Query only where a page needs caching; default to plain hooks. Lean.
- **Pages:** Login (server-rendered, §7) · Dashboard (status + metrics) · Users (list / add / edit caps /
  reset pw / remove) · Library (roots list/add/remove, **Rescan** button, **Upload** dropzone + progress).
- **Serving** (research-backed): `vite build` → `admin-ui/dist` → embed via **`memory-serve`** (fallback:
  `rust-embed` + an axum SPA handler). Served at `/admin`; SPA deep links return `200` via
  `.fallback(ServeFile::new("index.html"))`; API/OAuth routes registered first so they win. Hashed assets →
  `Cache-Control: public, max-age=31536000, immutable`; `index.html` → `no-cache`. One artifact, nothing to mount.
- **Base path:** build-time `base: "/admin/"` in `vite.config.ts`, matching the router `basename` and the axum
  mount. A runtime-configurable base is **out of scope** for v1 (documented Navidrome-style injection pattern
  noted for later).
- **Dev:** `vite dev` with `server.proxy` forwarding `/v0`, `/oauth`, `/admin/api` to the running Rust server
  (HMR). `memory-serve`/`rust-embed` disk-mode in debug so `cargo run` picks up a rebuilt `dist/`.
- **Build integration:** an **xtask** step builds the UI (`npm ci && npm run build` in `admin-ui`) before the
  embedding cargo build; wired into CI and release packaging. **No `build.rs` invoking npm** (keeps
  `cargo build`/`cargo install` hermetic). `admin-ui` is **not** a cargo workspace member.

## 6. Theme (`admin-ui/src/theme.css`)

Day/Night palettes ported directly from `app/rune/src/theme.rs`. The Rune side decodes these hex literals to
linear sRGB for the GPU; the browser wants plain sRGB, so **the hex values drop straight into CSS with no
conversion**. Tokens: `bg, fg, card, primary, accent, muted, border, text-secondary, online, warning, danger`.

```css
:root{ --bg:#fbfaf8; --fg:#2c2621; --card:#f7f6f2; --primary:#563c29; --accent:#c07859;
       --muted:#f0eeea; --border:#e5e1dc; --text-secondary:#6b6157;
       --online:#4f8a5b; --warning:#b5811f; --danger:#b23a32; }
@media (prefers-color-scheme:dark){ :root{ --bg:#110f1a; --fg:#e9e9ed; --card:#1b1825;
       --primary:#ac94db; --accent:#dd9a3c; --muted:#221f2d; --border:#2a2735;
       --text-secondary:#9a94ab; --online:#7fd99a; --warning:#e3b655; --danger:#e2726a; } }
:root[data-theme="dark"]{ /* same as the dark block, wins over prefers-color-scheme */ }
:root[data-theme="light"]{ /* same as the light block */ }
```

Tailwind v4 `@theme` maps the variables to utilities. `theme.css` is the single source; the server-rendered
login page inlines the same variables so the login screen and the app are visibly one product.

## 7. Login page: restyle `render_login_form`

Keep it server-rendered (it is the OAuth redirect target and must echo hidden params). Replace the bare
`format!` HTML with a themed layout using the §6 tokens: centred card on `--bg`, brand mark, `--accent`
submit, `--danger` error text, honours `prefers-color-scheme`. Still a `format!` string with HTML-escaped
hidden fields, with **no template-engine dependency added**. The CSS is the inlined theme variables plus a small
static block.

## 8. Web auth flow

1. SPA (public OAuth client) redirects to `/authorize` (themed login page).
2. Login → authorization code → SPA exchanges at `/token` with PKCE → access token whose **scopes = the
   user's caps**.
3. SPA calls `/admin/api/*` with `Authorization: Bearer <access>`; a `403` means a missing capability,
   a `401` means expired/invalid → redirect to login.

Same-origin, so no CORS. v1 keeps the access token in memory (per D8).

## 9. Error handling

```rust
pub enum CommandError { BadRequest(String), Unauthorized, Forbidden, NotFound, Conflict(String), Other(anyhow::Error) }
```

HTTP mapping: `400 / 401 / 403 / 404 / 409 / 500`. `Other` is an opaque `500` (no internals leaked, matching
current `/v0`). `Forbidden` is specifically the missing-capability case. CLI prints the message to stderr and
exits non-zero. The existing `DomainError` is folded in (its `Unauthorized/NotFound/Other` map through).

## 10. Repo layout

```
crates/soul-server/
  src/command/{mod,users,library,status}.rs   # AdminCommand, Capability, Ctx, CommandOutput, CommandError
  src/proto/admin.rs                           # /admin/api router + embedded-UI mount + SPA fallback
  src/roots.rs                                 # RootsStore (managed JSON, seeded from config)
  src/metrics.rs                               # Metrics counters
  src/index.rs                                 # + ArcSwap<CoreIndex> hot-swap
  src/store.rs                                 # UserRec gains caps; ensure_admin(); set_caps/passwd/remove/list
  src/auth/signer.rs                           # scope claim mint + return on verify
  src/bin/soul-server.rs                       # clap gains admin subcommands (1:1 with AdminCommand)
  admin-ui/                                    # Vite + React + TS + Tailwind v4 (NOT a cargo member)
    src/{main.tsx,theme.css,api.ts,pages/*}  vite.config.ts  package.json
xtask/                                         # + build-admin-ui step before the embedding cargo build
```

New crate deps (smallest that do the job, per the project's dependency ethos): `arc-swap`, `memory-serve`
(or `rust-embed`), and `axum`'s `multipart` feature. All MUST pass `cargo deny` / `cargo machete`.

## 11. Testing

- **Command unit tests** per command against a fake `Ctx` (reuse the existing `FakeIndex`/`FakeUsers`/`FakeMedia`).
- **`tests/http.rs`**: capability enforcement (`403` when a required scope is absent, `200` with `*`),
  upload → rescan → `index_version` bump roundtrip, index hot-swap visible to a subsequent `/v0/index`,
  the caps migration (`ensure_admin`).
- **`tests/cli.rs`** (`assert_cmd`): one case per admin subcommand incl. `user set-caps` and `upload`.
- **Frontend**: a few vitest component tests (Users table, Upload dropzone states) + a `vite build` check in CI.
  Playwright e2e optional (one login→list smoke via the available Playwright MCP), not a v1 gate.
- All within existing quality gates: 0 dead code, `cargo machete`, ratcheted lints, `cargo deny`, jscpd,
  no em-dashes, commit-msg policy.

## 12. Implementation phases (dependency order; each independently shippable)

- **A: Command layer + capabilities + CLI parity.** `AdminCommand`, `Capability`, `Ctx`, `CommandOutput`,
  `CommandError`; `UserRec.caps` + migration + token scopes; clap subcommands. Fully tested headless.
- **B: HTTP admin API + runtime mutability.** `ArcSwap` index, `RootsStore`, `Metrics`, `/admin/api/*`,
  scope enforcement, multipart upload. `tests/http.rs`.
- **C: React UI + embedding.** `admin-ui` project, pages, `theme.css`, `memory-serve` mount, xtask build step,
  dev proxy.
- **D: Themed login page.** Restyle `render_login_form` with the shared tokens.

## Out of scope (v1)

Runtime-configurable base path; UI i18n; httpOnly-cookie refresh (hardening follow-up); Subsonic-compat shim
(the reserved `subsonic_secret` field is untouched); per-user *private* libraries / quotas; shared playlists
(the capability seam is in place, so `PlaylistsShare` + a command land when the feature does).

## Addendum 2026-12-06: web auth correction (supersedes D5 and section 8)

A pre-implementation review of the live code found the existing OAuth `/authorize` + `/token` flow is
hard-wired for exactly one client, the desktop app: `client_id` must be the literal `"soul-player"` (no client
registry) and `redirect_uri` must be a loopback URL (`http://127.0.0.1...` or `[::1]`, scheme `http` only).
A browser admin SPA served from the server's own `https://` origin is rejected with 400, so D5's "the SPA
reuses the existing redirect flow" is not achievable without broadening the OAuth server. Decision (approved
2026-12-06): the web UI authenticates via a first-party, same-origin login endpoint instead. The auth-code /
PKCE redirect exists to protect third-party public clients; the admin UI is first-party and same-origin, so it
gains nothing from the redirect dance.

Corrected contract:
- New `POST /admin/api/login` (JSON `{ "username", "password" }`): verifies via the existing blocking Argon2id
  `verify_credentials`, IP-throttled through the same `state.throttle` as `/authorize` POST (429 on trip), and
  on success mints the same token pair as `/token` (reusing `mint_token_pair` / caps -> scope). Response is the
  existing `TokenSuccess` shape: `{ access_token, token_type: "Bearer", expires_in, refresh_token, scope }`.
  401 on bad credentials (JSON `{ "error": "unauthorized" }`, reusing the shared command-error helper so bad password and unknown user are indistinguishable), 429 when throttled (`{ "error": "throttled" }`).
- Token refresh reuses the existing `POST /token` with `grant_type=refresh_token` (form-urlencoded), which is
  NOT client_id/redirect-gated, so the SPA can refresh without any OAuth server change.
- The desktop OAuth 2.1 loopback flow is UNCHANGED. The server-rendered `/authorize` login page remains for the
  desktop client and is what Phase D restyles. The web SPA gets its own themed login route (Phase C) that POSTs
  to `/admin/api/login`; both share the same `theme.css` tokens, so both login screens look like one product.
- Token handling (per D8): access token in memory; the refresh token is held in memory and used to silently
  renew on a 401 once, else redirect to the SPA login route. httpOnly-cookie refresh remains the documented
  hardening follow-up.

This adds one small backend endpoint to Phase C (folded into the auth slice) and one SPA login page; it removes
the need to touch the OAuth client/redirect validation at all.
