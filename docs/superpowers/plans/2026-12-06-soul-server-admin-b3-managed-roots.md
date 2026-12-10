# soul-server admin, Phase B3: managed roots (implementation plan)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development. Steps use checkbox (`- [ ]`) syntax.

**Goal:** Let an operator add/remove library roots at runtime (and offline), with a durable authoritative roots list, so the served catalog's root set is no longer frozen at config-load time.

**Decision (roots source of truth):** `config.roots` SEEDS a managed `RootsStore` (a JSON file) on first run; the store is thereafter AUTHORITATIVE. `rescan` scans the store's current roots; `roots-add`/`roots-remove` mutate the store and trigger a rescan. This reconciles the `index.rs` "roots never churn mid-process" assumption: the server now re-scans a changed set deliberately through the swap.

**Architecture:** B2's `SwappableIndex::rescan` currently re-scans its own construction-time `roots`. B3 changes `rescan` to take the roots to scan as an argument, sourced from the `RootsStore`, and threads a `RootsStore` handle through `AppState` and `Ctx`. **B3a** adds the store + makes `rescan` store-driven (foundation). **B3b** adds the `roots-list`/`roots-add`/`roots-remove` commands with rescan-on-change.

**Base branch:** `feat/soul-server-admin-b3` off post-B2 `origin/main` (d2e365c).

## Global Constraints
- Edition 2024; `#![deny(missing_docs)]`. No em-dashes. Conventional Commits, no attribution trailers. `CARGO_TARGET_DIR=E:/soul-target`.
- **Verify the HOST workspace before every push** (`crates/soul-player-host` builds `AppServices`/`AppState` + calls `SwappableIndex::rescan` is internal, but the `Rescan` trait signature change and `AppState` field addition can ripple): `CARGO_TARGET_DIR=E:/soul-target-host cargo clippy --manifest-path crates/soul-player-host/Cargo.toml --all-targets -- -D warnings`.
- Do not modify `FileUsers::verify`/`Signer::verify`. Stage only named files (untracked `app/rune/`, `err.txt` never staged). No new crate deps (serde/toml/anyhow already present).
- Roots compare case-insensitively on Windows (match `CoreIndex::source_uid_of`'s filesystem reality): compare via `a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())` under `cfg(windows)`, exact `==` otherwise.

---

### Task 1 (B3a): `RootsStore` + store-driven rescan

**Files:**
- Create: `crates/soul-server/src/roots.rs`
- Modify: `crates/soul-server/src/lib.rs` (documented `pub mod roots;`)
- Modify: `crates/soul-server/src/command/mod.rs` (`Rescan::rescan` takes `&[PathBuf]`; `Ctx.roots: Option<&dyn RootsPort>`)
- Modify: `crates/soul-server/src/swappable.rs` (`rescan(&self, roots: &[PathBuf])`; drop the stored `roots` field; `Rescan` impl + tests)
- Modify: `crates/soul-server/src/command/library.rs` (`rescan` fn reads roots from `ctx.roots`)
- Modify: `crates/soul-server/src/proto/native.rs` (`AppState.roots: Arc<RootsStore>`; `AppState::new` takes it; `admin_command` sets `Ctx.roots`)
- Modify: `crates/soul-server/src/bin/soul-server.rs` (`run_serve` opens the store seeded from config, scans its roots, passes it to `AppState::new`)
- Modify: `crates/soul-server/tests/http.rs` + host harness (`AppState::new` new arg)

- [ ] **Step 1: `RootsStore` + `RootsPort` (roots.rs)**

```rust
//! Managed, durable library-roots store: the authoritative list of root
//! directories the server scans. Seeded from `config.roots` on first run,
//! then mutated by the `roots-add`/`roots-remove` admin commands. A JSON file
//! with atomic temp+rename persistence, mirroring the user store.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// The command-layer view of the managed roots list.
pub trait RootsPort: Send + Sync {
    /// The current authoritative roots, in order.
    fn list(&self) -> Vec<PathBuf>;
    /// Add `root`; `Ok(false)` if it was already present (case-insensitive on Windows).
    fn add(&self, root: PathBuf) -> Result<bool>;
    /// Remove `root`; `Ok(false)` if it was not present.
    fn remove(&self, root: &Path) -> Result<bool>;
}

#[derive(Default, Serialize, Deserialize)]
struct RootsState {
    roots: Vec<PathBuf>,
}

/// Flat-file authoritative roots store.
pub struct RootsStore {
    path: PathBuf,
    state: Mutex<RootsState>,
}

/// Whether two root paths denote the same root (case-insensitive on Windows).
fn same_root(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

impl RootsStore {
    /// Open the store at `path`. If the file is absent, seed it from `seed`
    /// (the config roots) and persist once, so the config list becomes the
    /// initial authoritative set exactly once and later edits are preserved.
    pub fn open(path: &Path, seed: &[PathBuf]) -> Result<Self> {
        let existed = path.exists();
        let state = if existed {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("reading roots store {}", path.display()))?;
            serde_json::from_str(&text)
                .with_context(|| format!("parsing roots store {}", path.display()))?
        } else {
            RootsState { roots: seed.to_vec() }
        };
        let store = Self { path: path.to_path_buf(), state: Mutex::new(state) };
        if !existed {
            let guard = store.lock()?;
            store.persist(&guard)?;
        }
        Ok(store)
    }

    fn lock(&self) -> Result<MutexGuard<'_, RootsState>> {
        self.state.lock().map_err(|_| anyhow::anyhow!("roots store lock poisoned"))
    }

    fn persist(&self, state: &RootsState) -> Result<()> {
        let json = serde_json::to_string_pretty(state).context("serializing roots store")?;
        let tmp = self.path.with_extension("tmp");
        std::fs::write(&tmp, json).with_context(|| format!("writing {}", tmp.display()))?;
        std::fs::rename(&tmp, &self.path)
            .with_context(|| format!("finalizing roots store {}", self.path.display()))?;
        Ok(())
    }
}

impl RootsPort for RootsStore {
    fn list(&self) -> Vec<PathBuf> {
        self.lock().map(|s| s.roots.clone()).unwrap_or_default()
    }

    fn add(&self, root: PathBuf) -> Result<bool> {
        let mut state = self.lock()?;
        if state.roots.iter().any(|r| same_root(r, &root)) {
            return Ok(false);
        }
        state.roots.push(root);
        self.persist(&state)?;
        Ok(true)
    }

    fn remove(&self, root: &Path) -> Result<bool> {
        let mut state = self.lock()?;
        let before = state.roots.len();
        state.roots.retain(|r| !same_root(r, root));
        let removed = state.roots.len() != before;
        if removed {
            self.persist(&state)?;
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeds_from_config_only_on_first_open_then_persists_edits() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("roots.json");
        let seed = vec![PathBuf::from("/music/a")];

        let store = RootsStore::open(&path, &seed).unwrap();
        assert_eq!(store.list(), seed);
        assert!(store.add(PathBuf::from("/music/b")).unwrap());
        assert!(!store.add(PathBuf::from("/music/a")).unwrap(), "dup is a no-op");

        // Reopen with a DIFFERENT seed: the persisted set wins, seed ignored.
        drop(store);
        let reopened = RootsStore::open(&path, &[PathBuf::from("/ignored")]).unwrap();
        assert_eq!(reopened.list(), vec![PathBuf::from("/music/a"), PathBuf::from("/music/b")]);
        assert!(reopened.remove(Path::new("/music/a")).unwrap());
        assert!(!reopened.remove(Path::new("/music/a")).unwrap());
        assert_eq!(reopened.list(), vec![PathBuf::from("/music/b")]);
    }
}
```

- [ ] **Step 2: `Rescan` takes roots; `Ctx.roots` (command/mod.rs)**
- Change the `Rescan` trait method to `fn rescan(&self, roots: &[std::path::PathBuf]) -> anyhow::Result<crate::domain::IndexVersion>;` and update its doc to "Rebuild from `roots` and swap in".
- Add to `Ctx`: `/// The managed roots store; `None` only in contexts that never touch roots.` then `pub roots: Option<&'a dyn crate::roots::RootsPort>,`.

- [ ] **Step 3: `SwappableIndex::rescan(roots)` (swappable.rs)**
- Drop the `roots: Vec<PathBuf>` field and the `roots` param of `from_core` (state_dir stays). Update `scan`/`scan_with_state` to not store roots.
- `SwappableIndex::rescan`: signature `pub fn rescan(&self, roots: &[PathBuf]) -> anyhow::Result<IndexVersion>`; inside, scan `roots.to_vec()` (via `scan_with_state(roots.to_vec(), dir)` / `scan(roots.to_vec())`), everything else (lock, next_version, stamp, store) unchanged.
- `impl Rescan for SwappableIndex { fn rescan(&self, roots: &[PathBuf]) -> ... { SwappableIndex::rescan(self, roots) } }`.
- Update the swappable.rs tests: `idx.rescan(&[testdata_dir()])` (both call sites), behavior otherwise identical.

- [ ] **Step 4: `library::rescan` reads roots from `ctx.roots`**
Replace `library::rescan` with:
```rust
pub(super) fn rescan(ctx: &Ctx) -> Result<CommandOutput, CommandError> {
    let Some(roots) = ctx.roots else {
        return Err(CommandError::BadRequest("roots store unavailable".into()));
    };
    let Some(rescan) = ctx.rescan else {
        return Err(CommandError::BadRequest(
            "rescan requires a running server (not available from the CLI)".into(),
        ));
    };
    let version = rescan.rescan(&roots.list()).map_err(CommandError::Other)?;
    Ok(CommandOutput::Rescanned { index_version: version.0 })
}
```
Update the library.rs tests: the `FakeRescan` impl becomes `fn rescan(&self, _roots: &[PathBuf]) -> ...`; add a `roots: Some(&fake_roots)` to the success-path `Ctx` (a tiny `FakeRoots` RootsPort returning a fixed list), and `roots: None` or `Some` as appropriate to the bad-request test. Add a `use std::path::PathBuf;`.

- [ ] **Step 5: `AppState.roots` + construction (native.rs, bin, tests, host)**
- `AppState` gains `pub roots: Arc<crate::roots::RootsStore>,`; `AppState::new(services, signer, issuer, access_ttl, roots)` takes it (append the param). Update the doc.
- `admin_command`: build `Ctx { users, actor, rescan: Some(&services.index), roots: Some(state.roots.as_ref()) }`. (Inside the `spawn_blocking` closure, clone the `Arc<RootsStore>` alongside `services` and reference it; `RootsStore` is `Send+Sync`.)
- `bin run_serve`: open the store seeded from config, scan ITS roots, pass to `AppState::new`:
  ```rust
  let roots_path = cfg.db.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| std::path::Path::new(".")).join("roots.json");
  let roots = std::sync::Arc::new(soul_server::roots::RootsStore::open(&roots_path, &cfg.roots)?);
  let index = soul_server::swappable::SwappableIndex::scan_with_state(roots.list(), &cfg.state_dir())?;
  // ... services ...
  let state = AppState::new(services, signer, issuer, ACCESS_TTL_SECS, roots);
  ```
- `tests/http.rs test_router` + the host test harness: `AppState::new(..)` now needs a 5th arg. Build a `RootsStore` from a temp `roots.json` seeded with the test's roots (`testdata_dir()` for http; the host's test roots for the harness) and pass `Arc::new(it)`.

- [ ] **Step 6: wire module, verify (incl host), commit**
`pub mod roots;` in lib.rs (documented). Update every `Ctx { .. }` literal that now lacks `roots` (compiler lists them: the command unit tests get `roots: None`). Then:
```
CARGO_TARGET_DIR=E:/soul-target cargo test -p soul-server
CARGO_TARGET_DIR=E:/soul-target cargo clippy -p soul-server --all-targets -- -D warnings
CARGO_TARGET_DIR=E:/soul-target-host cargo clippy --manifest-path crates/soul-player-host/Cargo.toml --all-targets -- -D warnings
cargo fmt -p soul-server
```
Commit (stage the touched soul-server files + both host files if changed):
```bash
git commit -m "feat(server): authoritative managed roots store drives rescan"
```

---

### Task 2 (B3b): roots-list / roots-add / roots-remove commands

**Files:**
- Modify: `crates/soul-server/src/command/mod.rs` (3 variants; `required_cap`; `run`; `CommandOutput::Roots`)
- Modify: `crates/soul-server/src/command/library.rs` (the three fns)
- Test: `crates/soul-server/tests/http.rs`

- [ ] **Step 1: enum + output + dispatch (command/mod.rs)**
Add variants:
```rust
    /// List the managed library roots.
    RootsList,
    /// Add a library root and rescan.
    RootsAdd {
        /// The root directory to add.
        path: std::path::PathBuf,
    },
    /// Remove a library root and rescan.
    RootsRemove {
        /// The root directory to remove.
        path: std::path::PathBuf,
    },
```
`required_cap`: add `AdminCommand::RootsList | AdminCommand::RootsAdd { .. } | AdminCommand::RootsRemove { .. } => Capability::LibraryManage` (grouped with `Rescan`). `run`: dispatch to `library::{roots_list, roots_add, roots_remove}`. Add `CommandOutput::Roots { roots: Vec<PathBuf> }` (documented field).

- [ ] **Step 2: command fns (library.rs)**
```rust
pub(super) fn roots_list(ctx: &Ctx) -> Result<CommandOutput, CommandError> {
    let Some(roots) = ctx.roots else {
        return Err(CommandError::BadRequest("roots store unavailable".into()));
    };
    Ok(CommandOutput::Roots { roots: roots.list() })
}

pub(super) fn roots_add(ctx: &Ctx, path: PathBuf) -> Result<CommandOutput, CommandError> {
    let Some(roots) = ctx.roots else {
        return Err(CommandError::BadRequest("roots store unavailable".into()));
    };
    if !roots.add(path).map_err(CommandError::Other)? {
        return Err(CommandError::Conflict("root already present".into()));
    }
    maybe_rescan(ctx, roots)
}

pub(super) fn roots_remove(ctx: &Ctx, path: PathBuf) -> Result<CommandOutput, CommandError> {
    let Some(roots) = ctx.roots else {
        return Err(CommandError::BadRequest("roots store unavailable".into()));
    };
    if !roots.remove(&path).map_err(CommandError::Other)? {
        return Err(CommandError::NotFound);
    }
    maybe_rescan(ctx, roots)
}

/// After a roots mutation: rescan live if a handle is present (HTTP), else
/// report the updated roots with a note that a restart applies them (CLI).
fn maybe_rescan(ctx: &Ctx, roots: &dyn crate::roots::RootsPort) -> Result<CommandOutput, CommandError> {
    if let Some(rescan) = ctx.rescan {
        rescan.rescan(&roots.list()).map_err(CommandError::Other)?;
    }
    Ok(CommandOutput::Roots { roots: roots.list() })
}
```
(Both add and remove return the updated `Roots` list; the live rescan is best-effort-applied when a handle is present. The CLI mutates the store and the change applies on the next server start/rescan.)

- [ ] **Step 3: tests (http.rs)**
```rust
#[tokio::test]
async fn admin_roots_add_list_remove_roundtrip_and_cap_gate() {
    let (router, _dir, services, _signer) = test_router();
    let token = login(&router).await; // All -> library:manage
    // Add a second root (a temp dir) and confirm it is listed.
    let extra = /* a tempdir path string */;
    let add = admin_command(&router, &token, serde_json::json!({ "command": "roots_add", "path": extra })).await;
    assert_eq!(add.status(), StatusCode::OK);
    let list = admin_command(&router, &token, serde_json::json!({ "command": "roots_list" })).await;
    let v: serde_json::Value = serde_json::from_slice(&body_bytes(list).await).unwrap();
    assert!(v["roots"].as_array().unwrap().iter().any(|r| r == &serde_json::json!(extra)));
    // Remove it.
    let rem = admin_command(&router, &token, serde_json::json!({ "command": "roots_remove", "path": extra })).await;
    assert_eq!(rem.status(), StatusCode::OK);
}

#[tokio::test]
async fn admin_roots_forbidden_without_library_manage() {
    let (router, _dir, services, _signer) = test_router();
    services.users.add_user("member", "pw", &[soul_server::capability::Capability::Stream]).unwrap();
    let token = login_as(&router, "member", "pw").await;
    let resp = admin_command(&router, &token, serde_json::json!({ "command": "roots_list" })).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}
```
(Use a real temp dir for `extra` so a triggered rescan can scan it; an empty dir scans to nothing, which is fine. If adding a nonexistent path makes the live rescan error, prefer a tempdir path that exists.)

- [ ] **Step 4: verify (incl host), commit**
Same four verify commands as Task 1 Step 6, then:
```bash
git commit -m "feat(server): roots-list/add/remove admin commands with live rescan"
```

---

## Self-Review
- B3a makes the store authoritative and `rescan` store-driven, with no new behavior for existing commands beyond `rescan` now reading the store (seeded from config, so an unmodified deployment scans exactly `config.roots` as before). The `Rescan` signature change ripples to swappable + library + the fakes; the `AppState::new` arg ripples to bin + http test + host harness.
- B3b adds the three commands; add/remove persist then live-rescan when a handle is present (HTTP) and otherwise take effect on restart (CLI) - the documented runtime/offline split, consistent with `rescan`.
- Cap: all roots commands require `library:manage` (grouped with `Rescan`); user commands stay `UsersManage`.
- Case-insensitive root comparison on Windows. Atomic persist (temp+rename). No new deps.
- Deferred: upload (B4), metrics (B5), the admin UI (C), themed login (D); validating that an added path exists/is a dir (the scan already skips unavailable roots per the host watched-folders contract); pruning a removed root's stale durable identity under state_dir.
- Type consistency: `RootsPort`/`RootsStore`, `Ctx.roots: Option<&dyn RootsPort>`, `Rescan::rescan(&[PathBuf])`, `CommandOutput::Roots { roots }`, and the `AppState::new` 5-arg form are consistent across roots.rs, command, swappable, native, bin, and the tests/host harness.
