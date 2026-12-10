# soul-server admin, Phase B1: token scopes + HTTP command dispatch (implementation plan)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax.

**Goal:** Make the capability model real over HTTP: access tokens carry the user's capabilities as OAuth scopes, the bearer gate exposes them, `/v0` streaming requires `stream`, and a new `POST /admin/api/command` endpoint dispatches the existing `AdminCommand`s with capability enforcement.

**Architecture:** Capabilities already exist (`capability.rs`) and the command engine already exists (`command/`, with `authorize()` and `CommandError`). The JWT already has a `scope: String` claim (today hardcoded `"library"`). B1 only wires these together: mint the user's caps into the scope at `/token`, parse them in the `Authed` extractor, enforce `stream` on `/v0`, and add the admin HTTP adapter. No index/upload/roots/metrics work (those are B2-B5).

**Tech Stack:** Rust 2024, axum 0.7, jsonwebtoken 9 (EdDSA), serde; test helpers in `tests/http.rs` (`test_router`, `login`).

**Base branch:** `feat/soul-server-admin-phase-b1` off `origin/main` (post-Phase-A). This plan was ground-truthed against that soul-server.

## Global Constraints

- **Edition 2024.** Crate `crates/soul-server` (root workspace member). `src/lib.rs` has `#![deny(missing_docs)]`: every `pub` item needs a `///` doc. Private items (extractors, handler fns) do not.
- **Do not weaken existing security:** leave `FileUsers::verify`'s CWE-204 timing defense untouched (B1 does not change `verify` at all). Keep EdDSA alg-pinning in `Signer::verify` unchanged.
- **Workspace lints deny warnings**; `cargo machete`/deny/jscpd run in CI. No new crate deps in B1 (axum `multipart` is NOT needed here).
- **No em-dashes** in source or commit messages (pre-commit hook rejects). Conventional Commits, no AI/attribution trailers.
- **Build/test with** `CARGO_TARGET_DIR=E:/soul-target`. Scope: `cargo test -p soul-server`.
- **Stage only the files each task names** (working tree has untracked `app/rune/`, `err.txt`). Stage `Cargo.lock` only if a dep actually changed (B1 adds none).
- Plan lives under gitignored `docs/superpowers/`; stage with `git add -f`.
- **Scope string vocabulary** (must match `capability.rs` exactly): `stream`, `library:upload`, `library:manage`, `users:manage`, `*`. A token's `scope` claim is these joined by single spaces.

---

### Task 1: Tokens carry the user's capabilities

**Files:**
- Modify: `crates/soul-server/src/capability.rs` (add `scopes_to_string` / `parse_scopes` + tests)
- Modify: `crates/soul-server/src/auth/signer.rs` (`mint` takes a scope; drop the `SCOPE` const)
- Modify: `crates/soul-server/src/domain/service.rs` (add `Services::caps_of`)
- Modify: `crates/soul-server/src/proto/native.rs` (`mint_token_pair` + `TokenSuccess` + discovery `scopes_supported`)

**Interfaces produced:**
- `Capability::scopes_to_string(caps: &[Capability]) -> String`, `Capability::parse_scopes(s: &str) -> Vec<Capability>`.
- `Signer::mint(&self, user: UserId, scope: &str, ttl_secs: u64, now_unix: u64) -> anyhow::Result<String>`.
- `Services::caps_of(&self, user: UserId) -> Vec<Capability>`.

- [ ] **Step 1: scope <-> caps helpers (capability.rs) with tests**

Add to `impl Capability` in `crates/soul-server/src/capability.rs`:

```rust
    /// Serialize a capability set into a space-delimited OAuth scope string.
    #[must_use]
    pub fn scopes_to_string(caps: &[Capability]) -> String {
        caps.iter().map(|c| c.scope()).collect::<Vec<_>>().join(" ")
    }

    /// Parse a space-delimited OAuth scope string into capabilities, ignoring
    /// any whitespace-separated token that is not a recognised capability.
    #[must_use]
    pub fn parse_scopes(s: &str) -> Vec<Capability> {
        s.split_whitespace().filter_map(Capability::from_scope).collect()
    }
```

Add tests to the `#[cfg(test)] mod tests` in that file:

```rust
    #[test]
    fn scopes_round_trip_through_a_space_delimited_string() {
        let caps = vec![Capability::Stream, Capability::UsersManage];
        let s = Capability::scopes_to_string(&caps);
        assert_eq!(s, "stream users:manage");
        assert_eq!(Capability::parse_scopes(&s), caps);
    }

    #[test]
    fn parse_scopes_ignores_unknown_tokens() {
        assert_eq!(Capability::parse_scopes("stream library nonsense *"), vec![Capability::Stream, Capability::All]);
        assert_eq!(Capability::parse_scopes(""), Vec::<Capability>::new());
    }
```

Run: `CARGO_TARGET_DIR=E:/soul-target cargo test -p soul-server --lib capability::` -> passes.

- [ ] **Step 2: `Signer::mint` takes a scope (signer.rs)**

In `crates/soul-server/src/auth/signer.rs`:
- Delete the `SCOPE` const (line 14-15: `const SCOPE: &str = "library";`).
- Change `mint`'s signature and the `scope` field it sets:

```rust
    /// Mints an EdDSA JWT access token for `user` carrying `scope` (a
    /// space-delimited OAuth scope string), valid for `ttl_secs` seconds from
    /// `now_unix`.
    pub fn mint(&self, user: UserId, scope: &str, ttl_secs: u64, now_unix: u64) -> anyhow::Result<String> {
        let claims = AccessClaims {
            iss: self.issuer.clone(),
            sub: user.to_string(),
            aud: AUDIENCE.to_string(),
            exp: usize::try_from(now_unix.saturating_add(ttl_secs))?,
            iat: usize::try_from(now_unix)?,
            scope: scope.to_string(),
        };
        let mut header = Header::new(Algorithm::EdDSA);
        header.kid = Some(self.kid.clone());
        Ok(encode(&header, &claims, &self.encoding_key)?)
    }
```

If `signer.rs` has a `#[cfg(test)]` test that calls `mint(user, ttl, now)`, update it to `mint(user, "stream", ttl, now)` (and, if it asserts the scope claim, assert `"stream"`).

- [ ] **Step 3: `Services::caps_of` (service.rs)**

In `crates/soul-server/src/domain/service.rs`, add a method returning a user's capabilities via the existing `list()`. Place it in an impl block bounded on `U: UserStore` (the first block; if that block's `U` is unbounded, add `U: UserStore` to it or add a dedicated `impl<I, M, U: UserStore> Services<I, M, U>` block). Add the imports `use crate::capability::Capability;` and `use crate::domain::ports::UserView;` if not already present (UserView only if referenced; `caps_of` can avoid naming it):

```rust
    /// The capabilities held by `user`, or an empty set if the user no longer
    /// exists. Used at token-mint time to stamp the access token's scope.
    pub fn caps_of(&self, user: UserId) -> Vec<Capability> {
        self.users
            .list()
            .into_iter()
            .find(|u| u.id == user)
            .map(|u| u.caps)
            .unwrap_or_default()
    }
```

- [ ] **Step 4: mint the caps at `/token` + reflect in discovery (native.rs)**

In `crates/soul-server/src/proto/native.rs`:

4a. Add the import (with the other `use crate::...` lines): `use crate::capability::Capability;`

4b. Change `TokenSuccess.scope` from `&'static str` to `String`:

```rust
#[derive(Serialize)]
struct TokenSuccess {
    access_token: String,
    token_type: &'static str,
    expires_in: u64,
    refresh_token: String,
    scope: String,
}
```

4c. Rewrite `mint_token_pair` to compute the scope from the user's caps:

```rust
fn mint_token_pair(state: &AppState, user: UserId, refresh_token: String, now: u64) -> Response {
    let scope = Capability::scopes_to_string(&state.caps_of(user));
    match state.signer.mint(user, &scope, state.access_ttl, now) {
        Ok(access_token) => Json(TokenSuccess {
            access_token,
            token_type: "Bearer",
            expires_in: state.access_ttl,
            refresh_token,
            scope,
        })
        .into_response(),
        Err(_) => oauth_error(StatusCode::INTERNAL_SERVER_ERROR, "server_error"),
    }
}
```

(`state.caps_of(user)` resolves through `AppState`'s `Deref` to `AppServices`.)

4d. In `openid_configuration`, replace `"scopes_supported": ["library"],` with the capability scopes:

```rust
        "scopes_supported": ["stream", "library:upload", "library:manage", "users:manage"],
```

- [ ] **Step 5: build, test, lint, commit**

Run: `CARGO_TARGET_DIR=E:/soul-target cargo test -p soul-server` (all pass; the existing `oauth_authorization_code_and_refresh_flow_end_to_end` http test still passes, now with a non-"library" scope for the All-capped seed user), then `cargo clippy -p soul-server --all-targets -- -D warnings` and `cargo fmt -p soul-server`.

```bash
git add crates/soul-server/src/capability.rs crates/soul-server/src/auth/signer.rs crates/soul-server/src/domain/service.rs crates/soul-server/src/proto/native.rs
git commit -m "feat(server): mint user capabilities into the access-token scope"
```

Note: if the http test asserted `scope == "library"` in the `/token` response, update it to assert the seed user's scope is `"*"` (the seeded first user holds `All`). Stage `tests/http.rs` with the others if so.

---

### Task 2: `Authed` exposes capabilities; `/v0` requires `stream`

**Files:**
- Modify: `crates/soul-server/src/proto/native.rs` (`Authed` struct + extractor; new `StreamAuthed` extractor; swap it into the four `/v0` media handlers)
- Test: `crates/soul-server/tests/http.rs`

**Interfaces consumed:** `Capability::parse_scopes` (Task 1), `Capability::grants` (exists).

- [ ] **Step 1: write failing http tests**

Add to `crates/soul-server/tests/http.rs`. These need a token for a user WITHOUT `stream`. Use the `test_router()` return value (it hands back `Arc<AppServices>`), seed a second user, and a parametrized login. First add a `login_as` helper next to the existing `login` (which logs in as `u`/`p`); factor `login`'s body to call `login_as(router, "u", "p")`. Then:

```rust
#[tokio::test]
async fn v0_index_rejects_a_token_without_the_stream_capability() {
    let (router, _dir, services, _signer) = test_router();
    // Seed a user who can manage users but cannot stream.
    services
        .users
        .add_user("nostream", "pw", &[soul_server::capability::Capability::UsersManage])
        .unwrap();
    let token = login_as(&router, "nostream", "pw").await;

    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v0/index")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn v0_index_allows_a_token_with_stream() {
    let (router, _dir, _services, _signer) = test_router();
    // The seeded first user `u` holds `All`, which grants `stream`.
    let token = login(&router).await;
    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v0/index")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}
```

(Match the existing imports/style in `http.rs` for `Request`/`Body`/`StatusCode`/`oneshot`.)

- [ ] **Step 2: `Authed` carries caps; add `StreamAuthed`**

Replace the `Authed` struct + impl (native.rs lines ~152-170) with:

```rust
/// A request authenticated via `Authorization: Bearer <token>`, resolved to
/// the user id and the capabilities carried in the token's scope. Any handler
/// taking this rejects a missing or invalid token with `401` before running.
struct Authed {
    #[allow(dead_code)]
    user: UserId,
    caps: Vec<Capability>,
}

#[async_trait]
impl axum::extract::FromRequestParts<AppState> for Authed {
    type Rejection = StatusCode;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        let token = bearer_token(&parts.headers).ok_or(StatusCode::UNAUTHORIZED)?;
        let claims = state.signer.verify(token, now_unix()).ok_or(StatusCode::UNAUTHORIZED)?;
        let user: UserId = claims.sub.parse().map_err(|_| StatusCode::UNAUTHORIZED)?;
        Ok(Authed { user, caps: Capability::parse_scopes(&claims.scope) })
    }
}

/// `Authed` plus the `stream` capability. Rejects an authenticated token that
/// lacks `stream` with `403`. Used by the `/v0` media endpoints.
struct StreamAuthed(#[allow(dead_code)] UserId);

#[async_trait]
impl axum::extract::FromRequestParts<AppState> for StreamAuthed {
    type Rejection = StatusCode;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        let authed = Authed::from_request_parts(parts, state).await?;
        if !Capability::grants(&authed.caps, Capability::Stream) {
            return Err(StatusCode::FORBIDDEN);
        }
        Ok(StreamAuthed(authed.user))
    }
}
```

- [ ] **Step 3: require `stream` on the `/v0` media handlers**

In the four handlers `index`, `track`, `side`, `thumb`, change their auth argument type from `Authed` to `StreamAuthed` (the parameter is currently `_auth: Authed`; make it `_auth: StreamAuthed`). Leave `ping` (no auth) and `art` (returns 410) unchanged. Do NOT change `index`'s other logic.

- [ ] **Step 4: test, lint, commit**

Run: `CARGO_TARGET_DIR=E:/soul-target cargo test -p soul-server` (new + existing http tests pass; the `track`/`side`/`thumb` tests use the `login()` All-token so still 200), clippy clean, fmt clean.

```bash
git add crates/soul-server/src/proto/native.rs crates/soul-server/tests/http.rs
git commit -m "feat(server): carry capabilities in the bearer gate and require stream for /v0"
```

---

### Task 3: `POST /admin/api/command` adapter

**Files:**
- Modify: `crates/soul-server/src/proto/native.rs` (the handler, the `CommandError`->status mapping, the route)
- Test: `crates/soul-server/tests/http.rs`

**Interfaces consumed:** `AdminCommand`, `Ctx`, `CommandOutput`, `CommandError`, `authorize` (all from `crate::command`, Phase A); `Authed` (Task 2).

- [ ] **Step 1: write failing http tests**

Add to `crates/soul-server/tests/http.rs`:

```rust
/// POST a JSON AdminCommand with a bearer token; return the response.
async fn admin_command(router: &Router, token: &str, body: serde_json::Value) -> axum::response::Response {
    router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/api/command")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&body).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn admin_command_user_list_succeeds_for_an_admin_token() {
    let (router, _dir, _services, _signer) = test_router();
    let token = login(&router).await; // seed user `u` holds All
    let resp = admin_command(&router, &token, serde_json::json!({ "command": "user_list" })).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = body_bytes(resp).await;
    let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["output"], "users");
    assert!(v["users"].as_array().unwrap().iter().any(|u| u["name"] == "u"));
}

#[tokio::test]
async fn admin_command_is_forbidden_without_users_manage() {
    let (router, _dir, services, _signer) = test_router();
    services
        .users
        .add_user("member", "pw", &[soul_server::capability::Capability::Stream])
        .unwrap();
    let token = login_as(&router, "member", "pw").await;
    let resp = admin_command(&router, &token, serde_json::json!({ "command": "user_list" })).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn admin_command_remove_unknown_user_is_404() {
    let (router, _dir, _services, _signer) = test_router();
    let token = login(&router).await;
    let resp = admin_command(&router, &token, serde_json::json!({ "command": "user_remove", "id": 9999 })).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn admin_command_without_a_token_is_401() {
    let (router, _dir, _services, _signer) = test_router();
    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/api/command")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"command":"user_list"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}
```

- [ ] **Step 2: the handler + error mapping + route**

In `crates/soul-server/src/proto/native.rs`:

2a. Add imports with the other `use crate::...` lines:

```rust
use crate::command::{AdminCommand, CommandError, Ctx, authorize};
```

2b. Add the error mapping and handler (near the other handlers):

```rust
/// Map a [`CommandError`] to an HTTP response: the documented status plus a
/// `{"error": "..."}` JSON body. `Other` is an opaque `500` (no internals
/// leaked), matching the `/v0` posture.
fn command_error_response(error: &CommandError) -> Response {
    let (status, message) = match error {
        CommandError::BadRequest(m) => (StatusCode::BAD_REQUEST, m.clone()),
        CommandError::Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized".to_string()),
        CommandError::Forbidden(cap) => (StatusCode::FORBIDDEN, format!("requires capability {cap}")),
        CommandError::NotFound => (StatusCode::NOT_FOUND, "not found".to_string()),
        CommandError::Conflict(m) => (StatusCode::CONFLICT, m.clone()),
        CommandError::Other(_) => (StatusCode::INTERNAL_SERVER_ERROR, "server error".to_string()),
    };
    (status, Json(serde_json::json!({ "error": message }))).into_response()
}

/// `POST /admin/api/command`: execute one `AdminCommand` carried as a JSON
/// body, gated on the caller token's capabilities. The single HTTP door into
/// the command layer; the CLI is the other.
async fn admin_command(
    State(state): State<AppState>,
    auth: Authed,
    Json(cmd): Json<AdminCommand>,
) -> Response {
    if let Err(error) = authorize(&cmd, &auth.caps) {
        return command_error_response(&error);
    }
    let ctx = Ctx { users: &state.services.users };
    match cmd.run(&ctx) {
        Ok(output) => (StatusCode::OK, Json(output)).into_response(),
        Err(error) => command_error_response(&error),
    }
}
```

2c. Register the route in `router()` (before `.with_state(state)`):

```rust
        .route("/admin/api/command", post(admin_command))
```

- [ ] **Step 3: test, lint, commit**

Run: `CARGO_TARGET_DIR=E:/soul-target cargo test -p soul-server` (all pass), clippy clean, fmt clean.

```bash
git add crates/soul-server/src/proto/native.rs crates/soul-server/tests/http.rs
git commit -m "feat(server): POST /admin/api/command dispatches capability-gated admin commands"
```

---

## Self-Review

**Spec coverage (B1 slice):** token caps minting (Task 1), bearer caps + `/v0` stream gate (Task 2), HTTP command dispatch with capability enforcement + `CommandError`->status (Task 3). Out of scope and deferred to B2-B5: index hot-swap/rescan, roots, upload (multipart), metrics, and the `Status` command.

**Security checks:** `FileUsers::verify` and `Signer::verify` (alg-pinning) are untouched (B1 adds `caps_of` + changes only `mint`'s scope argument). Admin dispatch is gated by `authorize(cmd, token_caps)` before `run`; `/v0` now requires `stream`. The `Json(cmd)` password field (serde, for HTTP user-add) rides the request body, not argv.

**Known behavior change:** tokens now carry the user's real caps instead of the constant `"library"`. Any token minted before deploy (scope `"library"`) parses to zero capabilities, so `/v0` and `/admin` reject it until the client re-authenticates (tokens are 1h-lived). Document in the PR.

**Type consistency:** `mint(user, scope, ttl, now)` call site in `mint_token_pair` matches the new signature; `TokenSuccess.scope: String`; `Authed { user, caps }` field names match their uses (`auth.caps` in `admin_command`, `authed.caps` in `StreamAuthed`); scope strings match `capability.rs`. `caps_of` uses the existing `UserStore::list()` (no trait change, no fake changes).

## Follow-on (B2-B5)
B2 runtime index mutability (`ArcSwap` + real `Rescan` + version bump); B3 managed roots (resolve config-vs-managed source of truth); B4 upload (axum `multipart` + ingest write path); B5 `Status`/metrics. The `/authorize` requested-scope narrowing (grant caps intersect requested) is a deferred refinement; B1 grants the user's full caps.
