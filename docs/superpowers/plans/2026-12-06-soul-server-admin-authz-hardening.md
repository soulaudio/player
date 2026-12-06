# soul-server admin: authz hardening (implementation plan)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development. Steps use checkbox (`- [ ]`) syntax.

**Goal:** Make the user-mutation commands actor-aware so a non-`*` `users:manage` user cannot escalate their own privileges, cannot act on users more privileged than themselves, and nobody can orphan the last administrator.

**Why:** B1 made `/admin/api/command` network-reachable. Review found `users:manage` is de-facto full admin: a holder can self-escalate (`user_set_caps` self to `["*"]`) or seize the operator account (`user_passwd`/`user_remove`). This slice closes that, and also adds the runtime last-admin guard deferred from Phase A.

**Invariant (the whole design in one sentence):** a token `User` actor may grant only capabilities it holds, may act (set-caps / passwd / remove / add) only on a target whose current capabilities are a subset of its own, may not change its own capabilities, and no actor may remove or downgrade the sole `All` holder. The local CLI operator (`Actor::Operator`) has implicit full authority and is exempt from the actor-relative checks, but is still subject to the last-admin guard.

**Base branch:** `feat/soul-server-admin-authz-hardening` off post-B1 `origin/main` (dfeabb2).

## Global Constraints
- Edition 2024; `#![deny(missing_docs)]` (new pub items documented; private items need none). No em-dashes. Conventional Commits, no attribution trailers. `CARGO_TARGET_DIR=E:/soul-target`. No new crate deps.
- **Verify the host workspace before pushing** (soul-server API changes break `soul-player-host`): `CARGO_TARGET_DIR=E:/soul-target-host cargo clippy --manifest-path crates/soul-player-host/Cargo.toml --all-targets -- -D warnings`. (This slice changes `CommandError::Forbidden`'s payload and `Ctx`, which host does not use directly, but verify regardless.)
- Do not modify `FileUsers::verify`/`Signer::verify`. Stage only the files each task names (untracked `app/rune/`, `err.txt` must never be staged).
- Capability semantics: `Capability::grants(held, req)` is true iff `held` contains `All` or contains `req` exactly.

---

### Task 1: Actor model + escalation prevention

**Files:**
- Modify: `crates/soul-server/src/command/mod.rs` (`Actor` enum; `Ctx.actor`; `CommandError::Forbidden(String)`; `authorize`; existing tests' `Ctx`)
- Modify: `crates/soul-server/src/command/users.rs` (`add` + `set_caps` escalation guards; new tests)
- Modify: `crates/soul-server/src/bin/soul-server.rs` (`run_admin` builds `Ctx` with `Actor::Operator`)
- Modify: `crates/soul-server/src/proto/native.rs` (`admin_command` builds `Ctx` with `Actor::User`; `command_error_response` `Forbidden` arm)
- Test: `crates/soul-server/tests/http.rs`

- [ ] **Step 1: `Actor` + `Ctx.actor` + `Forbidden(String)` (command/mod.rs)**

Replace the `Ctx` struct (lines 16-21) with the `Actor` type and an actor-carrying `Ctx`:

```rust
/// The authority a command runs under. The CLI operator is local root (full
/// authority, not a stored user); an HTTP caller is the token's user and the
/// capabilities carried in its scope.
pub enum Actor {
    /// The local CLI operator: implicit full authority. Exempt from the
    /// actor-relative guards (grant-subset, target-subset, self-target), but
    /// still subject to the last-admin guard.
    Operator,
    /// A token-authenticated user acting with its granted capabilities.
    User {
        /// The acting user's id.
        id: UserId,
        /// The capabilities carried in the acting user's token.
        caps: Vec<Capability>,
    },
}

impl Actor {
    /// Whether this actor's own capabilities include every capability in
    /// `caps`. `Operator` holds everything; a `User` must hold each
    /// (via [`Capability::grants`], so `All` satisfies any).
    #[must_use]
    pub fn holds_all_of(&self, caps: &[Capability]) -> bool {
        match self {
            Actor::Operator => true,
            Actor::User { caps: held, .. } => caps.iter().all(|c| Capability::grants(held, *c)),
        }
    }

    /// This actor's user id, or `None` for the CLI operator.
    #[must_use]
    pub fn user_id(&self) -> Option<UserId> {
        match self {
            Actor::Operator => None,
            Actor::User { id, .. } => Some(*id),
        }
    }
}

/// The ports and caller a command runs against. Later phases extend this with
/// the index, roots, and metrics.
pub struct Ctx<'a> {
    /// The user/credential store.
    pub users: &'a dyn UserStore,
    /// The caller's authority (used by the user-mutation guards).
    pub actor: Actor,
}
```

Change `CommandError::Forbidden` to carry a message:

```rust
    /// The caller is not permitted this action (missing capability, or an
    /// actor-relative guard): 403.
    #[error("forbidden: {0}")]
    Forbidden(String),
```

Update `authorize` (lines 147-154) to build the message:

```rust
pub fn authorize(cmd: &AdminCommand, held: &[Capability]) -> Result<(), CommandError> {
    let required = cmd.required_cap();
    if Capability::grants(held, required) {
        Ok(())
    } else {
        Err(CommandError::Forbidden(format!(
            "requires capability {}",
            required.scope()
        )))
    }
}
```

- [ ] **Step 2: escalation guards in `add` + `set_caps` (users.rs)**

Add the import if needed (`use crate::command::Actor;` is reachable via `crate::command::{...}` - extend the existing `use crate::command::{CommandError, CommandOutput, Ctx};` to include `Actor`).

In `add`, after the empty-name/empty-password checks and `let name = name.trim();`, before `add_user`, add the grant-subset guard:

```rust
    if !ctx.actor.holds_all_of(caps) {
        return Err(CommandError::Forbidden(
            "cannot grant capabilities you do not hold".into(),
        ));
    }
```

Replace `set_caps` (lines 86-96) with the escalation-guarded version (target-subset + last-admin come in Task 2; this task adds self-target + grant-subset):

```rust
pub(super) fn set_caps(
    ctx: &Ctx,
    id: UserId,
    caps: &[Capability],
) -> Result<CommandOutput, CommandError> {
    if ctx.actor.user_id() == Some(id) {
        return Err(CommandError::Forbidden(
            "cannot change your own capabilities".into(),
        ));
    }
    if !ctx.actor.holds_all_of(caps) {
        return Err(CommandError::Forbidden(
            "cannot grant capabilities you do not hold".into(),
        ));
    }
    if ctx.users.set_caps(id, caps).map_err(CommandError::Other)? {
        Ok(CommandOutput::Done)
    } else {
        Err(CommandError::NotFound)
    }
}
```

- [ ] **Step 3: thread `Actor` through the adapters + existing tests**

3a. `crates/soul-server/src/bin/soul-server.rs` `run_admin`: change `let ctx = Ctx { users: &users };` to:

```rust
    let ctx = Ctx {
        users: &users,
        actor: soul_server::command::Actor::Operator,
    };
```

3b. `crates/soul-server/src/proto/native.rs` `admin_command`: change the `Ctx` construction to carry the token user, and import `Actor`. The handler currently builds `Ctx { users: &state.services.users }`; change to:

```rust
    let ctx = Ctx {
        users: &state.services.users,
        actor: Actor::User { id: auth.user, caps: auth.caps.clone() },
    };
```

(Add `Actor` to the `use crate::command::{...}` import. `auth.caps` is already used by `authorize(&cmd, &auth.caps)` just above; clone there or reorder so the `authorize` borrow finishes first. Simplest: call `authorize(&cmd, &auth.caps)` first (as today), then move `auth.caps` into the `Ctx` without clone: `caps: auth.caps`. Since `auth` is owned by the handler, moving `auth.caps` and `auth.user` into `Ctx` after the `authorize` borrow ends is fine.)

Remove the now-obsolete `#[allow(dead_code)]` on `Authed.user` if present (it is now read).

3c. `command_error_response` in native.rs: the `Forbidden` arm currently is `CommandError::Forbidden(cap) => (StatusCode::FORBIDDEN, format!("requires capability {cap}"))`. Change it to use the message directly:

```rust
        CommandError::Forbidden(message) => (StatusCode::FORBIDDEN, message.clone()),
```

3d. `crates/soul-server/src/command/mod.rs` existing `#[cfg(test)] mod tests`: every `Ctx { users: &users }` becomes `Ctx { users: &users, actor: Actor::Operator }` (so existing behavior is preserved - Operator bypasses the new guards). In `authorize_denies_without_the_cap_and_allows_all`, the assertion `Err(CommandError::Forbidden("users:manage"))` no longer matches (Forbidden now carries a `String`); change it to:

```rust
        assert!(matches!(
            authorize(&cmd, &[Capability::Stream]),
            Err(CommandError::Forbidden(ref m)) if m.contains("users:manage")
        ));
```

- [ ] **Step 4: tests (command/mod.rs unit + http.rs)**

Add to `command/mod.rs` `mod tests` (the `MemUsers` fake is already defined there; it mirrors first-user-forced-`All`):

```rust
    #[test]
    fn a_non_admin_user_cannot_grant_caps_it_does_not_hold() {
        let users = MemUsers::default();
        users.add_user("admin", "pw", &[]).unwrap(); // first -> All
        let member = users.add_user("member", "pw", &[Capability::UsersManage]).unwrap();
        let ctx = Ctx {
            users: &users,
            actor: Actor::User { id: member, caps: vec![Capability::UsersManage] },
        };
        // Try to create a user holding `*` while only holding users:manage.
        let err = AdminCommand::UserAdd {
            name: "x".into(),
            password: "pw".into(),
            caps: vec![Capability::All],
        }
        .run(&ctx)
        .unwrap_err();
        assert!(matches!(err, CommandError::Forbidden(_)));
    }

    #[test]
    fn a_user_cannot_change_its_own_caps() {
        let users = MemUsers::default();
        users.add_user("admin", "pw", &[]).unwrap();
        let member = users.add_user("member", "pw", &[Capability::UsersManage]).unwrap();
        let ctx = Ctx {
            users: &users,
            actor: Actor::User { id: member, caps: vec![Capability::UsersManage] },
        };
        let err = AdminCommand::UserSetCaps { id: member, caps: vec![Capability::All] }
            .run(&ctx)
            .unwrap_err();
        assert!(matches!(err, CommandError::Forbidden(_)));
    }

    #[test]
    fn the_operator_may_grant_anything() {
        let users = MemUsers::default();
        users.add_user("admin", "pw", &[]).unwrap();
        let ctx = Ctx { users: &users, actor: Actor::Operator };
        // Operator creates an all-capped user: allowed.
        AdminCommand::UserAdd { name: "x".into(), password: "pw".into(), caps: vec![Capability::All] }
            .run(&ctx)
            .expect("operator may grant All");
    }
```

Add to `tests/http.rs` a token-path test (a `users:manage`-only user is rejected from self-escalating over HTTP). Seed via the `test_router` store handle, log in with `login_as`, and POST through the `admin_command` helper:

```rust
#[tokio::test]
async fn http_users_manage_user_cannot_self_escalate() {
    let (router, _dir, services, _signer) = test_router();
    let member = services
        .users
        .add_user("member", "pw", &[soul_server::capability::Capability::UsersManage])
        .unwrap();
    let token = login_as(&router, "member", "pw").await;
    let resp = admin_command(
        &router,
        &token,
        serde_json::json!({ "command": "user_set_caps", "id": member, "caps": ["*"] }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}
```

- [ ] **Step 5: verify, host-check, commit**

```
CARGO_TARGET_DIR=E:/soul-target cargo test -p soul-server
CARGO_TARGET_DIR=E:/soul-target cargo clippy -p soul-server --all-targets -- -D warnings
CARGO_TARGET_DIR=E:/soul-target-host cargo clippy --manifest-path crates/soul-player-host/Cargo.toml --all-targets -- -D warnings
cargo fmt -p soul-server
```
All green, then:
```bash
git add crates/soul-server/src/command/mod.rs crates/soul-server/src/command/users.rs crates/soul-server/src/bin/soul-server.rs crates/soul-server/src/proto/native.rs crates/soul-server/tests/http.rs
git commit -m "feat(server): actor-aware admin commands block capability self-escalation"
```

---

### Task 2: target-subset + last-admin guards

**Files:**
- Modify: `crates/soul-server/src/command/users.rs` (`set_caps` / `remove` / `passwd` target-subset + last-admin; helpers)
- Test: `crates/soul-server/src/command/mod.rs` (unit) + `crates/soul-server/tests/http.rs`

**Interfaces consumed:** `Actor::holds_all_of` (Task 1), `Ctx.actor`.

- [ ] **Step 1: helpers in users.rs**

Add near the top of `users.rs` (after the imports):

```rust
/// The target user's current capabilities, or `None` if no such user exists.
fn target_caps(ctx: &Ctx, id: UserId) -> Option<Vec<Capability>> {
    ctx.users.list().into_iter().find(|u| u.id == id).map(|u| u.caps)
}

/// How many users currently hold the `All` capability (the administrators).
fn admin_count(ctx: &Ctx) -> usize {
    ctx.users
        .list()
        .iter()
        .filter(|u| u.caps.contains(&Capability::All))
        .count()
}
```

- [ ] **Step 2: guard `set_caps` (target-subset + last-admin downgrade)**

In `set_caps` (from Task 1), after the self-target and grant-subset checks and before calling `ctx.users.set_caps`, insert:

```rust
    let Some(current) = target_caps(ctx, id) else {
        return Err(CommandError::NotFound);
    };
    if !ctx.actor.holds_all_of(&current) {
        return Err(CommandError::Forbidden(
            "cannot modify a user whose capabilities you do not hold".into(),
        ));
    }
    if current.contains(&Capability::All)
        && !caps.contains(&Capability::All)
        && admin_count(ctx) == 1
    {
        return Err(CommandError::Conflict(
            "cannot downgrade the last administrator".into(),
        ));
    }
```

(The trailing `ctx.users.set_caps(id, caps)` now always finds the user, so its `Ok(false)` NotFound branch becomes unreachable in practice but stays as a defensive fallback.)

- [ ] **Step 3: guard `remove` (target-subset + last-admin)**

Replace `remove` (Task 1 left it unchanged from B1) with:

```rust
pub(super) fn remove(ctx: &Ctx, id: UserId) -> Result<CommandOutput, CommandError> {
    let Some(current) = target_caps(ctx, id) else {
        return Err(CommandError::NotFound);
    };
    if !ctx.actor.holds_all_of(&current) {
        return Err(CommandError::Forbidden(
            "cannot remove a user whose capabilities you do not hold".into(),
        ));
    }
    if current.contains(&Capability::All) && admin_count(ctx) == 1 {
        return Err(CommandError::Conflict(
            "cannot remove the last administrator".into(),
        ));
    }
    if ctx.users.remove(id).map_err(CommandError::Other)? {
        Ok(CommandOutput::Done)
    } else {
        Err(CommandError::NotFound)
    }
}
```

- [ ] **Step 4: guard `passwd` (target-subset)**

In `passwd`, after the empty-password check and before `set_password`, insert:

```rust
    let Some(current) = target_caps(ctx, id) else {
        return Err(CommandError::NotFound);
    };
    if !ctx.actor.holds_all_of(&current) {
        return Err(CommandError::Forbidden(
            "cannot change the password of a user whose capabilities you do not hold".into(),
        ));
    }
```

(A user changing its own password passes: the target's caps are the actor's own caps, trivially a subset.)

- [ ] **Step 5: tests**

Add to `command/mod.rs` `mod tests`:

```rust
    #[test]
    fn a_users_manage_user_cannot_touch_the_all_operator() {
        let users = MemUsers::default();
        let admin = users.add_user("admin", "pw", &[]).unwrap(); // All
        let member = users.add_user("member", "pw", &[Capability::UsersManage]).unwrap();
        let ctx = Ctx {
            users: &users,
            actor: Actor::User { id: member, caps: vec![Capability::UsersManage] },
        };
        // Cannot reset the admin's password, remove them, or re-cap them.
        assert!(matches!(
            AdminCommand::UserPasswd { id: admin, new_password: "x".into() }.run(&ctx).unwrap_err(),
            CommandError::Forbidden(_)
        ));
        assert!(matches!(
            AdminCommand::UserRemove { id: admin }.run(&ctx).unwrap_err(),
            CommandError::Forbidden(_)
        ));
    }

    #[test]
    fn the_last_administrator_cannot_be_removed_or_downgraded() {
        let users = MemUsers::default();
        let admin = users.add_user("admin", "pw", &[]).unwrap(); // the only All holder
        let ctx = Ctx { users: &users, actor: Actor::Operator };
        assert!(matches!(
            AdminCommand::UserRemove { id: admin }.run(&ctx).unwrap_err(),
            CommandError::Conflict(_)
        ));
        assert!(matches!(
            AdminCommand::UserSetCaps { id: admin, caps: vec![Capability::Stream] }.run(&ctx).unwrap_err(),
            CommandError::Conflict(_)
        ));
    }

    #[test]
    fn a_second_admin_lets_the_first_be_removed() {
        let users = MemUsers::default();
        let a = users.add_user("a", "pw", &[]).unwrap(); // All
        users.add_user("b", "pw", &[Capability::All]).unwrap(); // All (operator grants)
        let ctx = Ctx { users: &users, actor: Actor::Operator };
        AdminCommand::UserRemove { id: a }.run(&ctx).expect("two admins -> one removable");
    }
```

Note: `MemUsers::add_user` must honor the requested caps for non-first users (it does, per its Task-3/B1 definition: first user forced to `All`, others keep requested caps). Confirm `MemUsers` returns the stored id so `a`/`b`/`admin`/`member` bindings are correct.

Add one http.rs test that the last-admin guard is observable over HTTP (the seeded first user `u` is the only admin; removing it returns 409):

```rust
#[tokio::test]
async fn http_cannot_remove_the_last_admin() {
    let (router, _dir, services, _signer) = test_router();
    let u_id = services.users.list().into_iter().find(|x| x.name == "u").unwrap().id;
    let token = login(&router).await; // u holds All
    let resp = admin_command(&router, &token, serde_json::json!({ "command": "user_remove", "id": u_id })).await;
    assert_eq!(resp.status(), StatusCode::CONFLICT);
}
```

- [ ] **Step 6: verify, host-check, commit**

```
CARGO_TARGET_DIR=E:/soul-target cargo test -p soul-server
CARGO_TARGET_DIR=E:/soul-target cargo clippy -p soul-server --all-targets -- -D warnings
CARGO_TARGET_DIR=E:/soul-target-host cargo clippy --manifest-path crates/soul-player-host/Cargo.toml --all-targets -- -D warnings
cargo fmt -p soul-server
```
Then:
```bash
git add crates/soul-server/src/command/users.rs crates/soul-server/src/command/mod.rs crates/soul-server/tests/http.rs
git commit -m "feat(server): guard admin commands against privileged-target takeover and last-admin loss"
```

---

## Self-Review
- Invariant coverage: grant-subset (`add`/`set_caps`), self-target (`set_caps`), target-subset (`set_caps`/`remove`/`passwd`), last-admin (`remove`/`set_caps` downgrade). Operator bypasses actor-relative checks (`holds_all_of` true, `user_id` None) but is subject to last-admin.
- CLI unaffected behaviorally (operator = full authority); existing command/http tests keep passing because they now pass `Actor::Operator`.
- `CommandError::Forbidden` carries a `String` now; `authorize`, `command_error_response`, the CLI `Display`, and the one command test updated.
- Type consistency: `Actor`/`Ctx.actor`/`holds_all_of`/`user_id` names match across mod.rs, users.rs, and both adapters.
- Out of scope: role presets, per-capability audit logging, time-boxed admin - not needed. This closes the review's escalation/takeover finding and the Phase A last-admin item.
