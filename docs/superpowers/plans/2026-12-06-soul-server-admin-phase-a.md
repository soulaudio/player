# soul-server admin, Phase A: command layer + capabilities + CLI (implementation plan)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Introduce a single `AdminCommand` command layer with a capability-based authorization model and a full user-management CLI, replacing the ad-hoc `user add` subcommand.

**Architecture:** One `AdminCommand` enum (clap + serde derives) is the single execution path; a `Ctx` carries the ports a command runs against (Phase A: the user store only). A dedicated `Capability` type is the authorization unit, usable as a CLI `--cap` value now and an OAuth scope in Phase B. The user store gains capabilities plus list/remove/set-caps/set-password, with a migration that never locks an upgraded deployment out. HTTP, runtime index mutability, upload, roots, and the React UI are out of scope here and land in Phases B/C/D (separate plans).

**Tech Stack:** Rust (edition 2024), `clap` (derive), `serde`, `anyhow`, `thiserror`, `argon2`; test helpers `assert_cmd`, `tempfile`.

**Spec:** `docs/superpowers/specs/2026-12-06-soul-server-admin-command-ui-design.md` (sections 1 command layer, 2 capabilities, 10 layout, 11 testing, 12 phase A).

**Base:** `origin/main` (commit 541687b, #555). This plan was ground-truthed against that exact soul-server. Two canonical facts the implementer MUST respect:
1. `store.rs::FileUsers::verify` contains a deliberate CWE-204 timing-attack defense (`dummy_password_hash`). **Do not rewrite or remove `verify`.** Phase A only adds methods and changes `add_user`.
2. `bin/soul-server.rs::run_serve` uses `CoreIndex::scan_with_state(roots, &cfg.state_dir())`, `cfg.issuer()`, and a `map_or_else` signer dir. **Preserve `run_serve` verbatim.** Phase A only changes the subcommand surface.

## Global Constraints

- **Edition 2024, rust-version 1.85.** Crate: `crates/soul-server` (root workspace member).
- **`crates/soul-server/src/lib.rs` has `#![deny(missing_docs)]`.** Every `pub` item (including `pub mod` declarations, structs, enum variants, trait methods, and functions) needs a `///` doc comment. Private items (e.g. the `UserRec` struct and its fields) do not. Follow the crate's dense-doc style.
- **Workspace lints deny warnings** (`[lints] workspace = true`): no dead code, clippy clean. `cargo machete` + lints run in CI.
- **No em-dashes** anywhere in source or commit messages (pre-commit `em-dashes` hook rejects them; use a comma, colon, or parentheses).
- **Commit messages:** Conventional Commits; no AI/attribution trailers (commit-msg policy hook rejects them).
- **Dependencies:** Phase A adds no new crates (uses existing deps). Keep it that way.
- **Build/test with a non-`D:` target dir** to avoid local disk exhaustion: prefix cargo invocations with `CARGO_TARGET_DIR=E:/soul-target` (bash). CI uses its own.
- **Only stage the exact files each task names.** Do not `git add -A`; the working tree carries unrelated untracked files (`app/rune/`, `err.txt`) that must never be staged.
- **Test scoping:** `cargo test -p soul-server` runs this crate's lib + integration tests.
- This plan lives under `docs/superpowers/` which is gitignored; stage plan/spec files with `git add -f`.

---

### Task 1: `Capability` type

**Files:**
- Create: `crates/soul-server/src/capability.rs`
- Modify: `crates/soul-server/src/lib.rs` (add a documented `pub mod capability;` alongside the existing `pub mod` declarations)

**Interfaces:**
- Produces: `crate::capability::Capability` (enum: `Stream`, `LibraryUpload`, `LibraryManage`, `UsersManage`, `All`); `Capability::scope(self) -> &'static str`; `Capability::from_scope(&str) -> Option<Capability>`; `Capability::grants(held: &[Capability], required: Capability) -> bool`. Derives `Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, clap::ValueEnum`. Scope strings: `stream`, `library:upload`, `library:manage`, `users:manage`, `*`.

- [ ] **Step 1: Write the module with its tests**

Create `crates/soul-server/src/capability.rs`:

```rust
//! `Capability`: one unit of authorization a user holds. Its string form
//! (`scope`) is the canonical wire representation, used as a `--cap` CLI value
//! now and (from Phase B) as an OAuth scope stamped into access tokens. Kept
//! in its own module so the domain ports, the user store, the command layer,
//! and the token signer can each reference one type without coupling to each
//! other.

use clap::ValueEnum;
use serde::{Deserialize, Serialize};

/// One authorization capability. `All` is the operator/admin capability and
/// satisfies every check; the others gate a specific class of action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, ValueEnum)]
pub enum Capability {
    /// Read the catalog and stream tracks (the baseline every user needs).
    #[value(name = "stream")]
    #[serde(rename = "stream")]
    Stream,
    /// Upload or sync audio files into a library root.
    #[value(name = "library:upload")]
    #[serde(rename = "library:upload")]
    LibraryUpload,
    /// Rescan the library and add or remove roots.
    #[value(name = "library:manage")]
    #[serde(rename = "library:manage")]
    LibraryManage,
    /// Create, remove, and re-permission users.
    #[value(name = "users:manage")]
    #[serde(rename = "users:manage")]
    UsersManage,
    /// Every capability (the operator/admin). Satisfies any requirement.
    #[value(name = "*")]
    #[serde(rename = "*")]
    All,
}

impl Capability {
    /// The canonical scope string (OAuth scope and `--cap` CLI value).
    #[must_use]
    pub fn scope(self) -> &'static str {
        match self {
            Capability::Stream => "stream",
            Capability::LibraryUpload => "library:upload",
            Capability::LibraryManage => "library:manage",
            Capability::UsersManage => "users:manage",
            Capability::All => "*",
        }
    }

    /// Parse a scope string back into a capability, or `None` if unrecognised.
    #[must_use]
    pub fn from_scope(s: &str) -> Option<Self> {
        match s {
            "stream" => Some(Capability::Stream),
            "library:upload" => Some(Capability::LibraryUpload),
            "library:manage" => Some(Capability::LibraryManage),
            "users:manage" => Some(Capability::UsersManage),
            "*" => Some(Capability::All),
            _ => None,
        }
    }

    /// Does the `held` set satisfy `required`? `All` grants everything; any
    /// other capability must be held exactly.
    #[must_use]
    pub fn grants(held: &[Capability], required: Capability) -> bool {
        held.iter().any(|&c| c == Capability::All || c == required)
    }
}

#[cfg(test)]
mod tests {
    use super::Capability;

    #[test]
    fn scope_round_trips_for_every_variant() {
        for cap in [
            Capability::Stream,
            Capability::LibraryUpload,
            Capability::LibraryManage,
            Capability::UsersManage,
            Capability::All,
        ] {
            assert_eq!(Capability::from_scope(cap.scope()), Some(cap));
        }
        assert_eq!(Capability::from_scope("nope"), None);
    }

    #[test]
    fn all_grants_anything_and_exact_matches_grant() {
        assert!(Capability::grants(&[Capability::All], Capability::UsersManage));
        assert!(Capability::grants(
            &[Capability::Stream, Capability::LibraryUpload],
            Capability::LibraryUpload
        ));
    }

    #[test]
    fn missing_capability_is_denied() {
        assert!(!Capability::grants(
            &[Capability::Stream],
            Capability::UsersManage
        ));
        assert!(!Capability::grants(&[], Capability::Stream));
    }
}
```

In `crates/soul-server/src/lib.rs`, the modules are declared as documented `pub mod` lines (e.g. `/// OAuth 2.1 ...` above `pub mod auth;`). Add a documented declaration for the new module, keeping it grouped with the others (place it right after the `pub mod auth;` block):

```rust
/// Authorization capabilities (the `--cap` values and, from Phase B, OAuth scopes).
pub mod capability;
```

- [ ] **Step 2: Run tests to verify they pass (and the module compiles)**

Run: `CARGO_TARGET_DIR=E:/soul-target cargo test -p soul-server --lib capability::`
Expected: the three tests pass. (If `clap::ValueEnum` is unresolved, confirm `clap` is a dependency in `crates/soul-server/Cargo.toml`; it is.)

- [ ] **Step 3: Lint**

Run: `CARGO_TARGET_DIR=E:/soul-target cargo clippy -p soul-server --all-targets -- -D warnings`
Expected: no warnings (watch for any `missing_docs`).

- [ ] **Step 4: Commit**

```bash
git add crates/soul-server/src/capability.rs crates/soul-server/src/lib.rs
git commit -m "feat(server): add Capability type for the admin command layer"
```

---

### Task 2: Capabilities in the user store

**Files:**
- Modify: `crates/soul-server/src/domain/ports.rs` (extend `UserStore`, add `UserView`)
- Modify: `crates/soul-server/src/store.rs` (`UserRec.caps`, migration in `open`, change `add_user`, add four methods, add tests)
- Modify: `crates/soul-server/src/domain/service.rs` (update the test `FakeUsers` to the new trait)
- Test: `crates/soul-server/src/store.rs` (the existing `#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: `crate::capability::Capability` (Task 1).
- Produces:
  - `crate::domain::ports::UserView { id: UserId, name: String, caps: Vec<Capability> }` (derives `Clone, Debug, PartialEq, Eq, Serialize`).
  - Extended `UserStore` trait: `add_user(&self, user, pass, caps: &[Capability]) -> anyhow::Result<UserId>`; `list(&self) -> Vec<UserView>`; `remove(&self, id) -> anyhow::Result<bool>`; `set_caps(&self, id, caps: &[Capability]) -> anyhow::Result<bool>`; `set_password(&self, id, new_pass) -> anyhow::Result<bool>`. `verify` is unchanged.
  - Behaviour: the first user added to an empty store is forced to `[All]`; `FileUsers::open` normalises empty-caps records to `[Stream]` and grants `[All]` to the lowest-id user when no user holds `All`.

- [ ] **Step 1: Extend the `UserStore` port**

In `crates/soul-server/src/domain/ports.rs`, the `UserStore` trait currently reads (around lines 25-31):

```rust
/// The user/credential store backing login and user provisioning.
pub trait UserStore: Send + Sync {
    /// Verify a username/password, returning the user id on success.
    fn verify(&self, user: &str, pass: &str) -> Option<super::UserId>;
    /// Add a user with the given credentials, returning the new user id.
    fn add_user(&self, user: &str, pass: &str) -> anyhow::Result<super::UserId>;
}
```

Replace that trait (and add a `UserView` struct + the `Capability` import above it) with:

```rust
use crate::capability::Capability;

/// A user as exposed to the admin surface: identity and capabilities, never
/// the password hash.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct UserView {
    /// The user's server-local id.
    pub id: super::UserId,
    /// The user's login name.
    pub name: String,
    /// The capabilities the user holds.
    pub caps: Vec<Capability>,
}

/// The user/credential store backing login and user provisioning.
pub trait UserStore: Send + Sync {
    /// Verify a username/password, returning the user id on success.
    fn verify(&self, user: &str, pass: &str) -> Option<super::UserId>;
    /// Create a user with `caps`. The first user ever created in an empty
    /// store is forced to `[Capability::All]` regardless of `caps`.
    fn add_user(&self, user: &str, pass: &str, caps: &[Capability]) -> anyhow::Result<super::UserId>;
    /// All users (without password hashes), ascending by id.
    fn list(&self) -> Vec<UserView>;
    /// Remove a user by id. `Ok(false)` if no such user existed.
    fn remove(&self, id: super::UserId) -> anyhow::Result<bool>;
    /// Replace a user's capability set. `Ok(false)` if no such user existed.
    fn set_caps(&self, id: super::UserId, caps: &[Capability]) -> anyhow::Result<bool>;
    /// Replace a user's password. `Ok(false)` if no such user existed.
    fn set_password(&self, id: super::UserId, new_pass: &str) -> anyhow::Result<bool>;
}
```

(The `use` can also go at the top of the file with the other imports; placing it just above `UserView` is fine since this file currently has no other `use` lines.)

- [ ] **Step 2: Add `caps` to `UserRec` and migrate on open (store.rs)**

2a. Add the imports to `crates/soul-server/src/store.rs` near the existing `use crate::domain::ports::UserStore;` line:

```rust
use crate::capability::Capability;
use crate::domain::ports::UserView;
```

2b. Add a `caps` field to the private `UserRec` struct, after `pass_hash` (no doc comment needed; the struct is private):

```rust
    #[serde(default)]
    caps: Vec<Capability>,
```

2c. Replace the body of `FileUsers::open` (the method that currently loads `state` and returns `Ok(Self { ... })`) with a version that migrates and persists when it changed. The current method is:

```rust
    pub fn open(path: &Path) -> Result<Self> {
        let state = if path.exists() {
            let text = fs::read_to_string(path)
                .with_context(|| format!("reading user store {}", path.display()))?;
            serde_json::from_str(&text)
                .with_context(|| format!("parsing user store {}", path.display()))?
        } else {
            Store::default()
        };
        Ok(Self {
            path: path.to_path_buf(),
            state: Mutex::new(state),
        })
    }
```

Replace it with:

```rust
    pub fn open(path: &Path) -> Result<Self> {
        let mut state: Store = if path.exists() {
            let text = fs::read_to_string(path)
                .with_context(|| format!("reading user store {}", path.display()))?;
            serde_json::from_str(&text)
                .with_context(|| format!("parsing user store {}", path.display()))?
        } else {
            Store::default()
        };

        let changed = Self::migrate(&mut state);
        let store = Self {
            path: path.to_path_buf(),
            state: Mutex::new(state),
        };
        if changed {
            let guard = store.lock()?;
            store.persist(&guard)?;
        }
        Ok(store)
    }

    /// Bring a loaded store up to the current capability model: records with
    /// no capabilities default to `[Stream]`, and if no user holds `All` the
    /// lowest-id user is promoted to `[All]` so an upgraded deployment is
    /// never left without an administrator. Returns whether anything changed.
    fn migrate(state: &mut Store) -> bool {
        let mut changed = false;
        for user in &mut state.users {
            if user.caps.is_empty() {
                user.caps = vec![Capability::Stream];
                changed = true;
            }
        }
        let has_admin = state.users.iter().any(|u| u.caps.contains(&Capability::All));
        if !has_admin {
            if let Some(lowest) = state.users.iter_mut().min_by_key(|u| u.id) {
                lowest.caps = vec![Capability::All];
                changed = true;
            }
        }
        changed
    }
```

- [ ] **Step 3: Change `add_user` and add the four new methods (store.rs)**

In the `impl UserStore for FileUsers` block, **leave `verify` exactly as it is** (it holds a timing-attack defense against username enumeration). Replace only the existing `add_user` method:

```rust
    fn add_user(&self, user: &str, pass: &str) -> Result<UserId> {
        let pass_hash = Self::hash_password(pass)?;
        let mut store = self.lock()?;
        if store.users.iter().any(|u| u.name == user) {
            anyhow::bail!("user '{user}' already exists");
        }
        let id = store.users.iter().map(|u| u.id).max().unwrap_or(0) + 1;
        store.users.push(UserRec {
            id,
            name: user.to_string(),
            pass_hash,
            subsonic_secret: None,
        });
        self.persist(&store)?;
        Ok(id)
    }
```

with this version (new signature, first-user-forced-`*`, `caps` field set), and add the four new methods immediately after it, still inside the same `impl UserStore for FileUsers` block:

```rust
    fn add_user(&self, user: &str, pass: &str, caps: &[Capability]) -> Result<UserId> {
        let pass_hash = Self::hash_password(pass)?;
        let mut store = self.lock()?;
        if store.users.iter().any(|u| u.name == user) {
            anyhow::bail!("user '{user}' already exists");
        }
        // The first user in an empty store is always the administrator.
        let caps = if store.users.is_empty() {
            vec![Capability::All]
        } else {
            caps.to_vec()
        };
        let id = store.users.iter().map(|u| u.id).max().unwrap_or(0) + 1;
        store.users.push(UserRec {
            id,
            name: user.to_string(),
            pass_hash,
            caps,
            subsonic_secret: None,
        });
        self.persist(&store)?;
        Ok(id)
    }

    fn list(&self) -> Vec<UserView> {
        let Ok(store) = self.lock() else {
            return Vec::new();
        };
        let mut views: Vec<UserView> = store
            .users
            .iter()
            .map(|u| UserView {
                id: u.id,
                name: u.name.clone(),
                caps: u.caps.clone(),
            })
            .collect();
        views.sort_by_key(|u| u.id);
        views
    }

    fn remove(&self, id: UserId) -> Result<bool> {
        let mut store = self.lock()?;
        let before = store.users.len();
        store.users.retain(|u| u.id != id);
        let removed = store.users.len() != before;
        if removed {
            self.persist(&store)?;
        }
        Ok(removed)
    }

    fn set_caps(&self, id: UserId, caps: &[Capability]) -> Result<bool> {
        let mut store = self.lock()?;
        let Some(user) = store.users.iter_mut().find(|u| u.id == id) else {
            return Ok(false);
        };
        user.caps = caps.to_vec();
        self.persist(&store)?;
        Ok(true)
    }

    fn set_password(&self, id: UserId, new_pass: &str) -> Result<bool> {
        let pass_hash = Self::hash_password(new_pass)?;
        let mut store = self.lock()?;
        let Some(user) = store.users.iter_mut().find(|u| u.id == id) else {
            return Ok(false);
        };
        user.pass_hash = pass_hash;
        self.persist(&store)?;
        Ok(true)
    }
```

- [ ] **Step 4: Update existing tests and add capability tests (store.rs)**

The `#[cfg(test)] mod tests` block has existing tests that must be **kept** (refresh rotation, idle-expiry, and the username-enumeration timing defense). Make three surgical changes:

4a. Add the `Capability` import to the test module's `use` lines (it currently imports `FileUsers`, `RefreshStore`, `UserStore`):

```rust
    use crate::capability::Capability;
```

4b. Update the three existing `add_user(...)` call sites to pass an empty caps slice:
- in `add_user_then_verify_roundtrip`: `s.add_user("alice", "hunter2")` becomes `s.add_user("alice", "hunter2", &[])`
- in `an_unknown_user_verify_runs_the_timing_equalizing_dummy_hash`: `s.add_user("alice", "hunter2")` becomes `s.add_user("alice", "hunter2", &[])`
- in `add_user_rejects_duplicate_name`: both `s.add_user("alice", "hunter2")` and `s.add_user("alice", "different-pass")` gain a trailing `, &[]`

4c. Append these new tests inside the `mod tests` block (do not remove any existing test):

```rust
    #[test]
    fn first_user_is_forced_to_full_caps() {
        let dir = tempfile::tempdir().unwrap();
        let s = FileUsers::open(&dir.path().join("u.json")).unwrap();
        // Ask for only `stream`, but as the first user bob must become `*`.
        let id = s.add_user("bob", "pw", &[Capability::Stream]).unwrap();
        let caps = s.list().into_iter().find(|u| u.id == id).unwrap().caps;
        assert_eq!(caps, vec![Capability::All]);
    }

    #[test]
    fn second_user_keeps_requested_caps() {
        let dir = tempfile::tempdir().unwrap();
        let s = FileUsers::open(&dir.path().join("u.json")).unwrap();
        s.add_user("admin", "pw", &[]).unwrap(); // first -> All
        let id = s
            .add_user("carol", "pw", &[Capability::Stream, Capability::LibraryUpload])
            .unwrap();
        let caps = s.list().into_iter().find(|u| u.id == id).unwrap().caps;
        assert_eq!(caps, vec![Capability::Stream, Capability::LibraryUpload]);
    }

    #[test]
    fn remove_set_caps_and_set_password() {
        let dir = tempfile::tempdir().unwrap();
        let s = FileUsers::open(&dir.path().join("u.json")).unwrap();
        s.add_user("admin", "pw", &[]).unwrap(); // first -> All
        let id = s.add_user("dave", "pw", &[Capability::Stream]).unwrap();

        assert!(s.set_caps(id, &[Capability::Stream, Capability::LibraryManage]).unwrap());
        let caps = s.list().into_iter().find(|u| u.id == id).unwrap().caps;
        assert_eq!(caps, vec![Capability::Stream, Capability::LibraryManage]);

        assert!(s.set_password(id, "newpw").unwrap());
        assert_eq!(s.verify("dave", "newpw"), Some(id));

        assert!(s.remove(id).unwrap());
        assert!(!s.remove(id).unwrap(), "removing again reports not-found");
        assert_eq!(s.set_caps(id, &[]).unwrap(), false, "set_caps on a gone user is false");
        assert_eq!(s.set_password(id, "x").unwrap(), false);
    }

    #[test]
    fn open_migrates_a_pre_caps_store_to_an_admin() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("u.json");
        // A store file written before `caps` existed: two users, no caps field.
        std::fs::write(
            &path,
            r#"{"users":[
                {"id":1,"name":"old1","pass_hash":"x","subsonic_secret":null},
                {"id":2,"name":"old2","pass_hash":"y","subsonic_secret":null}
            ],"refresh":[]}"#,
        )
        .unwrap();

        let s = FileUsers::open(&path).unwrap();
        let users = s.list();
        let u1 = users.iter().find(|u| u.id == 1).unwrap();
        let u2 = users.iter().find(|u| u.id == 2).unwrap();
        assert_eq!(u1.caps, vec![Capability::All], "lowest id becomes admin");
        assert_eq!(u2.caps, vec![Capability::Stream], "others default to stream");
    }
```

- [ ] **Step 5: Run the store tests to verify they fail, then (after Steps 1-4) pass**

While writing Step 4 before Steps 1-3 are in place, the module will not compile (that is the red state). After Steps 1-4:
Run: `CARGO_TARGET_DIR=E:/soul-target cargo test -p soul-server --lib store::`
Expected: all existing tests plus the four new ones pass.

- [ ] **Step 6: Fix the `FakeUsers` test double in service.rs**

In `crates/soul-server/src/domain/service.rs`, the test module's `impl UserStore for FakeUsers` currently implements only `verify` and `add_user`. Replace that impl with one satisfying the extended trait:

```rust
    impl UserStore for FakeUsers {
        fn verify(&self, user: &str, pass: &str) -> Option<UserId> {
            (user == self.user && pass == self.pass).then_some(self.user_id)
        }

        fn add_user(&self, _user: &str, _pass: &str, _caps: &[crate::capability::Capability]) -> anyhow::Result<UserId> {
            anyhow::bail!("not needed by these tests")
        }

        fn list(&self) -> Vec<crate::domain::ports::UserView> {
            Vec::new()
        }

        fn remove(&self, _id: UserId) -> anyhow::Result<bool> {
            Ok(false)
        }

        fn set_caps(&self, _id: UserId, _caps: &[crate::capability::Capability]) -> anyhow::Result<bool> {
            Ok(false)
        }

        fn set_password(&self, _id: UserId, _new_pass: &str) -> anyhow::Result<bool> {
            Ok(false)
        }
    }
```

- [ ] **Step 7: Keep the binary compiling (stopgap)**

The binary still calls the old two-arg `add_user` in `run_user_command`. Change that one call from `store.add_user(&name, &password)?` to:

```rust
            let id = store.add_user(&name, &password, &[])?;
```

(Task 4 rewrites this binary; this keeps the workspace building in between.)

- [ ] **Step 8: Build the whole crate, then lint**

Run: `CARGO_TARGET_DIR=E:/soul-target cargo build -p soul-server --all-targets`
Expected: builds clean.
Run: `CARGO_TARGET_DIR=E:/soul-target cargo clippy -p soul-server --all-targets -- -D warnings`
Expected: no warnings.

- [ ] **Step 9: Commit**

```bash
git add crates/soul-server/src/domain/ports.rs crates/soul-server/src/store.rs crates/soul-server/src/domain/service.rs crates/soul-server/src/bin/soul-server.rs
git commit -m "feat(server): capabilities in the user store with migration"
```

---

### Task 3: The command layer

**Files:**
- Create: `crates/soul-server/src/command/mod.rs`
- Create: `crates/soul-server/src/command/users.rs`
- Modify: `crates/soul-server/src/lib.rs` (add a documented `pub mod command;`)

**Interfaces:**
- Consumes: `Capability` (Task 1); the extended `UserStore` + `UserView` (Task 2).
- Produces:
  - `crate::command::AdminCommand` (enum, derives `Debug, clap::Subcommand, serde::Deserialize`): variants `UserAdd { name, password, caps }`, `UserList`, `UserRemove { id }`, `UserPasswd { id, new_password }`, `UserSetCaps { id, caps }`.
  - `crate::command::Ctx<'a> { users: &'a dyn UserStore }`.
  - `crate::command::CommandOutput` (enum, `Serialize`): `UserCreated { id, name, caps }`, `Users(Vec<UserView>)`, `Done`.
  - `crate::command::CommandError` (enum, `thiserror::Error`): `BadRequest(String)`, `Unauthorized`, `Forbidden(&'static str)`, `NotFound`, `Conflict(String)`, `Other(anyhow::Error)`.
  - `AdminCommand::required_cap(&self) -> Capability`; `AdminCommand::run(self, &Ctx) -> Result<CommandOutput, CommandError>`; `command::authorize(&AdminCommand, held: &[Capability]) -> Result<(), CommandError>`.

- [ ] **Step 1: Write the command module with its tests**

Create `crates/soul-server/src/command/mod.rs`:

```rust
//! The command layer: one [`AdminCommand`] enum that the CLI (clap) parses
//! from argv and the HTTP admin API (serde, Phase B) parses from a JSON body,
//! plus the capability gate and the dispatch into the ports. Execution lives
//! here so both front doors share exactly one code path; the adapters only
//! translate I/O and supply the caller's capabilities.

mod users;

use clap::Subcommand;
use serde::Deserialize;

use crate::capability::Capability;
use crate::domain::UserId;
use crate::domain::ports::{UserStore, UserView};

/// The ports a command runs against. Phase A's user commands need only the
/// user store; later phases extend this with the index, roots, and metrics.
pub struct Ctx<'a> {
    /// The user/credential store.
    pub users: &'a dyn UserStore,
}

/// Every admin action, as one value. Parsed from CLI argv (`clap`) or an HTTP
/// JSON body (`serde`), then executed by [`AdminCommand::run`].
#[derive(Debug, Subcommand, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum AdminCommand {
    /// Create a user with the given capabilities. The first user ever created
    /// is forced to full `*` regardless of `--cap`.
    UserAdd {
        /// Login name.
        name: String,
        /// The user's password.
        #[arg(long = "password")]
        password: String,
        /// Capabilities to grant (repeat `--cap`). Empty is allowed.
        #[arg(long = "cap", value_enum)]
        #[serde(default)]
        caps: Vec<Capability>,
    },
    /// List all users and their capabilities.
    UserList,
    /// Remove a user by id.
    UserRemove {
        /// The id of the user to remove.
        id: UserId,
    },
    /// Replace a user's password.
    UserPasswd {
        /// The id of the user whose password to replace.
        id: UserId,
        /// The new password.
        #[arg(long = "password")]
        new_password: String,
    },
    /// Replace a user's capability set.
    UserSetCaps {
        /// The id of the user whose capabilities to replace.
        id: UserId,
        /// The new capability set (repeat `--cap`).
        #[arg(long = "cap", value_enum)]
        #[serde(default)]
        caps: Vec<Capability>,
    },
}

/// The payload of a successfully executed command: serialised to JSON by the
/// HTTP adapter (Phase B) and rendered to text by the CLI.
#[derive(Debug, serde::Serialize)]
#[serde(tag = "output", rename_all = "snake_case")]
pub enum CommandOutput {
    /// A user was created.
    UserCreated {
        /// The new user's id.
        id: UserId,
        /// The new user's name.
        name: String,
        /// The capabilities actually stored (reflects the first-user `*`).
        caps: Vec<Capability>,
    },
    /// A list of users.
    Users(Vec<UserView>),
    /// A mutation that succeeded with no payload (remove / passwd / set-caps).
    Done,
}

/// A command failure, mapped to an HTTP status by the adapter (Phase B) and to
/// a stderr message plus a non-zero exit by the CLI.
#[derive(Debug, thiserror::Error)]
pub enum CommandError {
    /// Malformed input (empty name, etc.): 400.
    #[error("{0}")]
    BadRequest(String),
    /// No or invalid credential: 401 (used by the HTTP adapter in Phase B).
    #[error("unauthorized")]
    Unauthorized,
    /// The caller lacks the required capability: 403.
    #[error("forbidden: requires capability {0}")]
    Forbidden(&'static str),
    /// The target does not exist: 404.
    #[error("not found")]
    NotFound,
    /// A uniqueness or state conflict (duplicate name): 409.
    #[error("{0}")]
    Conflict(String),
    /// Any other failure: 500.
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl AdminCommand {
    /// The capability a caller must hold to run this command.
    #[must_use]
    pub fn required_cap(&self) -> Capability {
        match self {
            AdminCommand::UserAdd { .. }
            | AdminCommand::UserList
            | AdminCommand::UserRemove { .. }
            | AdminCommand::UserPasswd { .. }
            | AdminCommand::UserSetCaps { .. } => Capability::UsersManage,
        }
    }

    /// Execute the command against `ctx`. Does NOT check capabilities; callers
    /// gate with [`authorize`] first (the CLI operator is implicitly `All`).
    pub fn run(self, ctx: &Ctx) -> Result<CommandOutput, CommandError> {
        match self {
            AdminCommand::UserAdd { name, password, caps } => {
                users::add(ctx, &name, &password, &caps)
            }
            AdminCommand::UserList => users::list(ctx),
            AdminCommand::UserRemove { id } => users::remove(ctx, id),
            AdminCommand::UserPasswd { id, new_password } => users::passwd(ctx, id, &new_password),
            AdminCommand::UserSetCaps { id, caps } => users::set_caps(ctx, id, &caps),
        }
    }
}

/// Gate `cmd` against a caller's `held` capabilities. The CLI passes the
/// operator's implicit `[Capability::All]`; the HTTP adapter (Phase B) passes
/// the access token's scopes.
pub fn authorize(cmd: &AdminCommand, held: &[Capability]) -> Result<(), CommandError> {
    let required = cmd.required_cap();
    if Capability::grants(held, required) {
        Ok(())
    } else {
        Err(CommandError::Forbidden(required.scope()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// An in-memory [`UserStore`] that mirrors `FileUsers`' first-user `*`
    /// rule, so command tests do not touch the filesystem.
    #[derive(Default)]
    struct MemUsers {
        rows: Mutex<Vec<UserView>>,
        next: Mutex<UserId>,
    }

    impl UserStore for MemUsers {
        fn verify(&self, _u: &str, _p: &str) -> Option<UserId> {
            None
        }
        fn add_user(&self, user: &str, _pass: &str, caps: &[Capability]) -> anyhow::Result<UserId> {
            let mut rows = self.rows.lock().unwrap();
            if rows.iter().any(|u| u.name == user) {
                anyhow::bail!("user '{user}' already exists");
            }
            let caps = if rows.is_empty() { vec![Capability::All] } else { caps.to_vec() };
            let mut next = self.next.lock().unwrap();
            *next += 1;
            let id = *next;
            rows.push(UserView { id, name: user.to_string(), caps });
            Ok(id)
        }
        fn list(&self) -> Vec<UserView> {
            let mut rows = self.rows.lock().unwrap().clone();
            rows.sort_by_key(|u| u.id);
            rows
        }
        fn remove(&self, id: UserId) -> anyhow::Result<bool> {
            let mut rows = self.rows.lock().unwrap();
            let before = rows.len();
            rows.retain(|u| u.id != id);
            Ok(rows.len() != before)
        }
        fn set_caps(&self, id: UserId, caps: &[Capability]) -> anyhow::Result<bool> {
            let mut rows = self.rows.lock().unwrap();
            match rows.iter_mut().find(|u| u.id == id) {
                Some(u) => { u.caps = caps.to_vec(); Ok(true) }
                None => Ok(false),
            }
        }
        fn set_password(&self, id: UserId, _p: &str) -> anyhow::Result<bool> {
            Ok(self.rows.lock().unwrap().iter().any(|u| u.id == id))
        }
    }

    #[test]
    fn user_add_forces_first_user_to_all() {
        let users = MemUsers::default();
        let ctx = Ctx { users: &users };
        let out = AdminCommand::UserAdd {
            name: "bob".into(),
            password: "pw".into(),
            caps: vec![Capability::Stream],
        }
        .run(&ctx)
        .unwrap();
        match out {
            CommandOutput::UserCreated { caps, name, .. } => {
                assert_eq!(name, "bob");
                assert_eq!(caps, vec![Capability::All]);
            }
            other => panic!("expected UserCreated, got {other:?}"),
        }
    }

    #[test]
    fn user_remove_unknown_is_not_found() {
        let users = MemUsers::default();
        let ctx = Ctx { users: &users };
        let err = AdminCommand::UserRemove { id: 99 }.run(&ctx).unwrap_err();
        assert!(matches!(err, CommandError::NotFound));
    }

    #[test]
    fn user_add_duplicate_is_conflict() {
        let users = MemUsers::default();
        let ctx = Ctx { users: &users };
        AdminCommand::UserAdd { name: "a".into(), password: "pw".into(), caps: vec![] }
            .run(&ctx)
            .unwrap();
        let err = AdminCommand::UserAdd { name: "a".into(), password: "pw".into(), caps: vec![] }
            .run(&ctx)
            .unwrap_err();
        assert!(matches!(err, CommandError::Conflict(_)));
    }

    #[test]
    fn authorize_denies_without_the_cap_and_allows_all() {
        let cmd = AdminCommand::UserList;
        assert!(matches!(
            authorize(&cmd, &[Capability::Stream]),
            Err(CommandError::Forbidden("users:manage"))
        ));
        assert!(authorize(&cmd, &[Capability::All]).is_ok());
        assert!(authorize(&cmd, &[Capability::UsersManage]).is_ok());
    }
}
```

Create `crates/soul-server/src/command/users.rs`:

```rust
//! Per-command logic for the user-management commands. Each function takes the
//! shared [`Ctx`](super::Ctx) and returns a [`CommandOutput`](super::CommandOutput)
//! or a [`CommandError`](super::CommandError); [`AdminCommand::run`](super::AdminCommand::run)
//! is the only caller.

use crate::capability::Capability;
use crate::command::{CommandError, CommandOutput, Ctx};
use crate::domain::UserId;

/// `user-add`: create a user, then report the capabilities actually stored
/// (so the first-user `*` override is visible to the caller).
pub(super) fn add(
    ctx: &Ctx,
    name: &str,
    password: &str,
    caps: &[Capability],
) -> Result<CommandOutput, CommandError> {
    if name.trim().is_empty() {
        return Err(CommandError::BadRequest("user name must not be empty".into()));
    }
    if password.is_empty() {
        return Err(CommandError::BadRequest("password must not be empty".into()));
    }
    let id = ctx
        .users
        .add_user(name, password, caps)
        .map_err(|e| CommandError::Conflict(e.to_string()))?;
    let caps = ctx
        .users
        .list()
        .into_iter()
        .find(|u| u.id == id)
        .map(|u| u.caps)
        .unwrap_or_default();
    Ok(CommandOutput::UserCreated { id, name: name.to_string(), caps })
}

/// `user-list`.
pub(super) fn list(ctx: &Ctx) -> Result<CommandOutput, CommandError> {
    Ok(CommandOutput::Users(ctx.users.list()))
}

/// `user-remove`: not-found when the id matched nothing.
pub(super) fn remove(ctx: &Ctx, id: UserId) -> Result<CommandOutput, CommandError> {
    if ctx.users.remove(id).map_err(CommandError::Other)? {
        Ok(CommandOutput::Done)
    } else {
        Err(CommandError::NotFound)
    }
}

/// `user-passwd`.
pub(super) fn passwd(ctx: &Ctx, id: UserId, new_password: &str) -> Result<CommandOutput, CommandError> {
    if new_password.is_empty() {
        return Err(CommandError::BadRequest("password must not be empty".into()));
    }
    if ctx.users.set_password(id, new_password).map_err(CommandError::Other)? {
        Ok(CommandOutput::Done)
    } else {
        Err(CommandError::NotFound)
    }
}

/// `user-set-caps`.
pub(super) fn set_caps(ctx: &Ctx, id: UserId, caps: &[Capability]) -> Result<CommandOutput, CommandError> {
    if ctx.users.set_caps(id, caps).map_err(CommandError::Other)? {
        Ok(CommandOutput::Done)
    } else {
        Err(CommandError::NotFound)
    }
}
```

In `crates/soul-server/src/lib.rs`, add a documented module declaration grouped with the others (after the `pub mod capability;` from Task 1):

```rust
/// The admin command layer: one `AdminCommand` the CLI and HTTP API both dispatch into.
pub mod command;
```

- [ ] **Step 2: Run tests to verify they pass**

Run: `CARGO_TARGET_DIR=E:/soul-target cargo test -p soul-server --lib command::`
Expected: the four `command::tests` pass.

- [ ] **Step 3: Lint**

Run: `CARGO_TARGET_DIR=E:/soul-target cargo clippy -p soul-server --all-targets -- -D warnings`
Expected: no warnings.

- [ ] **Step 4: Commit**

```bash
git add crates/soul-server/src/command/mod.rs crates/soul-server/src/command/users.rs crates/soul-server/src/lib.rs
git commit -m "feat(server): add the AdminCommand command layer"
```

---

### Task 4: CLI parity

**Files:**
- Modify: `crates/soul-server/src/bin/soul-server.rs` (replace the `User`/`UserCommand` subcommands with an `admin` subcommand dispatching through `AdminCommand`; keep `run_serve` unchanged)
- Test: `crates/soul-server/tests/cli.rs`

**Interfaces:**
- Consumes: `AdminCommand`, `Ctx`, `CommandOutput` (Task 3); `FileUsers` (Task 2); `config` (existing).
- Produces: the CLI surface `soul-server admin <user-add|user-list|user-remove|user-passwd|user-set-caps> ...`. `serve` is unchanged. The operator is implicitly `Capability::All` (no capability gate on the CLI path).

- [ ] **Step 1: Write the failing CLI tests**

Replace `crates/soul-server/tests/cli.rs` with:

```rust
//! Integration smoke tests for the `soul-server` CLI binary.

use assert_cmd::Command;

use soul_server::domain::ports::UserStore;
use soul_server::store::FileUsers;

/// Write a minimal config pointing `db` at `db_path`, return its path.
fn write_config(dir: &std::path::Path, db_path: &std::path::Path) -> std::path::PathBuf {
    let config_path = dir.join("soul-server.toml");
    std::fs::write(
        &config_path,
        format!(
            "bind = \"127.0.0.1:0\"\nroots = []\ndb = \"{}\"\n",
            db_path.display().to_string().replace('\\', "\\\\")
        ),
    )
    .unwrap();
    config_path
}

fn run(config: &std::path::Path, args: &[&str]) -> assert_cmd::assert::Assert {
    let mut full = vec!["--config", config.to_str().unwrap()];
    full.extend_from_slice(args);
    Command::cargo_bin("soul-server").unwrap().args(full).assert()
}

#[test]
fn admin_user_add_creates_a_verifiable_admin() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("u.json");
    let config = write_config(dir.path(), &db);

    run(&config, &["admin", "user-add", "bob", "--password", "pw"]).success();

    let store = FileUsers::open(&db).unwrap();
    let id = store.verify("bob", "pw").expect("bob should verify");
    // First user is forced to the admin capability.
    let caps = store.list().into_iter().find(|u| u.id == id).unwrap().caps;
    assert_eq!(caps, vec![soul_server::capability::Capability::All]);
}

#[test]
fn admin_user_list_shows_added_users() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("u.json");
    let config = write_config(dir.path(), &db);

    run(&config, &["admin", "user-add", "bob", "--password", "pw"]).success();
    run(&config, &["admin", "user-add", "carol", "--password", "pw", "--cap", "stream"]).success();

    let out = run(&config, &["admin", "user-list"]).success();
    let stdout = String::from_utf8_lossy(&out.get_output().stdout).to_string();
    assert!(stdout.contains("bob"), "list output should mention bob: {stdout}");
    assert!(stdout.contains("carol"), "list output should mention carol: {stdout}");
}

#[test]
fn admin_user_set_caps_and_remove() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("u.json");
    let config = write_config(dir.path(), &db);

    run(&config, &["admin", "user-add", "admin", "--password", "pw"]).success();
    run(&config, &["admin", "user-add", "dave", "--password", "pw", "--cap", "stream"]).success();

    let dave_id = {
        let store = FileUsers::open(&db).unwrap();
        store.list().into_iter().find(|u| u.name == "dave").unwrap().id
    };

    run(&config, &["admin", "user-set-caps", &dave_id.to_string(), "--cap", "library:upload"]).success();
    run(&config, &["admin", "user-remove", &dave_id.to_string()]).success();

    let store = FileUsers::open(&db).unwrap();
    assert!(store.list().into_iter().all(|u| u.name != "dave"), "dave should be gone");
}

#[test]
fn admin_user_remove_unknown_fails() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("u.json");
    let config = write_config(dir.path(), &db);
    // No users yet; removing id 1 must fail (non-zero exit).
    run(&config, &["admin", "user-remove", "1"]).failure();
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `CARGO_TARGET_DIR=E:/soul-target cargo test -p soul-server --test cli`
Expected: FAIL. The binary still exposes `user add`, not `admin user-add`.

- [ ] **Step 3: Rewrite the binary's subcommand surface (keep `run_serve`)**

In `crates/soul-server/src/bin/soul-server.rs`, make these changes and **do not touch `run_serve`**:

3a. Update the imports block. Remove `use soul_server::domain::ports::UserStore;`, remove the `rpassword` usage, and add the command-layer imports. The imports become:

```rust
use std::path::PathBuf;
use std::sync::Arc;

use clap::{Parser, Subcommand};

use soul_server::auth::signer::Signer;
use soul_server::command::{AdminCommand, CommandOutput, Ctx};
use soul_server::config;
use soul_server::domain::service::Services;
use soul_server::index::CoreIndex;
use soul_server::media::FsMedia;
use soul_server::proto::native::{self, AppState};
use soul_server::store::FileUsers;
```

3b. Replace the `Command` enum and delete the `UserCommand` enum. The `Command` enum becomes:

```rust
#[derive(Subcommand)]
enum Command {
    /// Run the HTTP server.
    Serve,
    /// Administer the server (users and capabilities; more in later phases).
    Admin {
        #[command(subcommand)]
        cmd: AdminCommand,
    },
}
```

3c. Update the `match` in `main`:

```rust
    match cli.command {
        Command::Serve => run_serve(&cli.config).await,
        Command::Admin { cmd } => run_admin(&cli.config, cmd),
    }
```

3d. Leave `run_serve` exactly as it is (it uses `CoreIndex::scan_with_state`, `cfg.issuer()`, `cfg.state_dir()`, and the `map_or_else` signer dir). Delete `run_user_command` and replace it with:

```rust
/// Run a single admin command against the user store. The local operator has
/// full authority, so no capability gate applies on the CLI path.
fn run_admin(config_path: &std::path::Path, cmd: AdminCommand) -> anyhow::Result<()> {
    let cfg = config::load(config_path)?;
    let users = FileUsers::open(&cfg.db)?;
    let ctx = Ctx { users: &users };
    match cmd.run(&ctx) {
        Ok(output) => {
            render(&output);
            Ok(())
        }
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    }
}

/// Render a command's output as plain text for the terminal.
fn render(output: &CommandOutput) {
    match output {
        CommandOutput::UserCreated { id, name, caps } => {
            println!("created user '{name}' (id {id}) caps: {}", caps_csv(caps));
        }
        CommandOutput::Users(users) => {
            for u in users {
                println!("{}\t{}\t{}", u.id, u.name, caps_csv(&u.caps));
            }
        }
        CommandOutput::Done => println!("ok"),
    }
}

/// Join capability scope strings for display.
fn caps_csv(caps: &[soul_server::capability::Capability]) -> String {
    caps.iter().map(|c| c.scope()).collect::<Vec<_>>().join(",")
}
```

Note: `Arc`, `Signer`, `Services`, `CoreIndex`, `FsMedia`, `native`, `AppState` all remain used by the untouched `run_serve`. `PathBuf` remains used by the `Cli` struct. If the compiler flags `rpassword` as an unused dependency (it was only used by the deleted `run_user_command`), that is expected; leave `Cargo.toml` as-is for this task and note it as a concern (a later phase may re-add a password prompt, or a cleanup task removes the dep). Do not remove dependencies in this task.

- [ ] **Step 4: Run tests to verify they pass**

Run: `CARGO_TARGET_DIR=E:/soul-target cargo test -p soul-server --test cli`
Expected: all four CLI tests pass.

- [ ] **Step 5: Full crate test + lint + fmt**

Run: `CARGO_TARGET_DIR=E:/soul-target cargo test -p soul-server`
Expected: lib + cli + http tests all pass.
Run: `CARGO_TARGET_DIR=E:/soul-target cargo clippy -p soul-server --all-targets -- -D warnings`
Expected: no warnings. If `rpassword` is now genuinely unused, clippy/`cargo machete` may flag it; if so, report it as a concern rather than editing `Cargo.toml` here (handle dependency hygiene as its own small follow-up so this task stays scoped to the CLI surface).
Run: `cargo fmt -p soul-server`
Expected: no diff (or apply it).

- [ ] **Step 6: Commit**

```bash
git add crates/soul-server/src/bin/soul-server.rs crates/soul-server/tests/cli.rs
git commit -m "feat(server): admin CLI parity through the command layer"
```

---

## Self-Review

**Spec coverage (Phase A scope, section 12-A):**
- Command layer (spec section 1): Task 3, `AdminCommand` enum with `required_cap`/`run`, `Ctx`, `CommandOutput`, `CommandError`. The single-enum two-front-door intent is met; the HTTP door is Phase B.
- Capabilities (spec section 2): Task 1 (`Capability` + scope strings + `grants`), Task 2 (`UserRec.caps`, first-user `*`, migration), Task 3 (`required_cap`, `authorize`). Token-scope minting and `/v0` `stream` enforcement are Phase B (no token path on the CLI).
- CLI parity (spec section 12-A): Task 4, every Phase A command reachable via `soul-server admin <...>`.
- Testing (spec section 11): command unit tests (Task 3), store tests incl. migration (Task 2, added without removing the existing refresh/idle/timing tests), `assert_cmd` CLI tests (Task 4).
- Deferred to later plans: `Status`/`Metrics`/`Rescan`/`Upload`/`Roots*` commands and the `Ctx` fields they need, the `/admin/api` adapter, runtime `ArcSwap` index, the React UI, the themed login page.

**Canonical-safety checks (the two things most likely to regress):**
- Task 2 Step 3 explicitly preserves `FileUsers::verify` (the CWE-204 timing defense); it only replaces `add_user` and appends methods.
- Task 2 Step 4 is additive on the test module and names the existing tests to keep (refresh rotation, idle-expiry, timing dummy).
- Task 4 Step 3d preserves `run_serve` verbatim (`scan_with_state`, `issuer`, `state_dir`).

**Placeholder scan:** No TBD/TODO; every code and test step carries complete source; every command shows its exact invocation and expected result.

**Type consistency:** `Capability` scope strings are identical across `capability.rs`, the `#[value]`/`#[serde]` attributes, and the CLI `--cap` values in the tests. `UserStore` method signatures match across `ports.rs`, `store.rs`, the `FakeUsers` double, and the `MemUsers` double. `AdminCommand`/`Ctx`/`CommandOutput`/`CommandError` names and fields are identical between Task 3 and the Task 4 binary. The three-argument `add_user` is consistent across the trait, both doubles, the store impl, the Task 2 Step 7 stopgap, and the command layer.

## Follow-on plans (not in this document)

- **Phase B:** `/admin/api/command` + `/admin/api/upload` adapter; token-scope minting and enforcement; `ArcSwap<CoreIndex>` hot-swap; `RootsStore`; `Metrics`; the `Status`/`Metrics`/`Rescan`/`Upload`/`Roots*` commands. Note: origin/main's `index.rs`/`config.rs`/`proto/native.rs` are considerably richer than the spec's "current state" snapshot assumed (the spec was drafted against an older soul-server); Phase B must be re-grounded against canonical before planning.
- **Phase C:** `admin-ui` Vite/React/Tailwind v4 project, embedding via `memory-serve`, xtask build step, dev proxy.
- **Phase D:** themed `render_login_form`.
