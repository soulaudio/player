# soul-server admin, Phase B2: runtime index mutability (implementation plan)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development. Steps use checkbox (`- [ ]`) syntax.

**Goal:** Make the served catalog hot-swappable at runtime so a future `rescan`/`upload` can rebuild it without a restart, and make the index version actually increment on each swap (the `/v0` ETag/skew machinery already assumes a changing version that today never changes).

**Architecture:** Today the index is a `CoreIndex` held by value inside `Services`, behind `Arc<AppServices>` - immutable, and its `version` `AtomicU64` is stuck at `1`. Introduce `SwappableIndex`, an `IndexPort` wrapping `arc_swap::ArcSwap<CoreIndex>` plus the roots, state dir, and a swap-counter version. Readers load a lock-free snapshot; a rescan rebuilds a fresh `CoreIndex` and atomically stores it, bumping the version. The handler surface is unchanged because the five index methods the handlers call (`version`, `thumb`, `side_file`, `locate`, `index_bytes`) all return owned data.

**Slices:** **B2a** introduces `SwappableIndex` as a drop-in (pure refactor, version still `1`, no behavior change). **B2b** adds `SwappableIndex::rescan`, the `Rescan` admin command, and the version bump (with the cover-ETag version stamp).

**Base branch:** `feat/soul-server-admin-b2` off post-hardening `origin/main` (3eb7100).

## Global Constraints
- Edition 2024; `#![deny(missing_docs)]` (new pub items documented). No em-dashes. Conventional Commits, no attribution trailers. `CARGO_TARGET_DIR=E:/soul-target`.
- **Verify the HOST workspace before every push** (it constructs `AppServices` in its remote test harness, so the `AppServices` type change in B2a WILL break it until fixed): `CARGO_TARGET_DIR=E:/soul-target-host cargo clippy --manifest-path crates/soul-player-host/Cargo.toml --all-targets -- -D warnings`.
- Do not modify `FileUsers::verify`/`Signer::verify`. Stage only named files (untracked `app/rune/`, `err.txt` never staged).
- New dep in B2a: `arc-swap = "1"` (must pass `cargo deny`/`cargo machete`; it is permissively licensed and used).

---

### Task 1 (B2a): introduce `SwappableIndex` as a drop-in

**Files:**
- Create: `crates/soul-server/src/swappable.rs`
- Modify: `crates/soul-server/src/lib.rs` (documented `pub mod swappable;`)
- Modify: `crates/soul-server/Cargo.toml` (`arc-swap = "1"`)
- Modify: `crates/soul-server/src/proto/native.rs` (`AppServices` type alias)
- Modify: `crates/soul-server/src/bin/soul-server.rs` (`run_serve` constructs `SwappableIndex::scan_with_state`)
- Modify: `crates/soul-server/tests/http.rs` (`test_router` uses `SwappableIndex::scan`)
- Modify: `crates/soul-player-host/src/remote.rs` + `crates/soul-player-host/tests/support/mod.rs` (test harness `AppServices` construction uses `SwappableIndex`)

**Interface produced:** `crate::swappable::SwappableIndex` (an `IndexPort`), with `scan(roots) -> Result<Self>`, `scan_with_state(roots, &Path) -> Result<Self>`, and delegating inherent methods for every `CoreIndex` method the handlers call on `services.index`.

- [ ] **Step 1: add the dep**
In `crates/soul-server/Cargo.toml` `[dependencies]`, add (alphabetical): `arc-swap = "1"`.

- [ ] **Step 2: write `SwappableIndex` (swappable.rs)**

```rust
//! `SwappableIndex`: an [`IndexPort`](crate::domain::ports::IndexPort) whose
//! backing [`CoreIndex`] can be atomically replaced at runtime (rescan/upload),
//! lock-free for readers. Each read loads an `Arc` snapshot; a swap stores a
//! freshly scanned `CoreIndex` and bumps the version. B2a adds no swap yet (the
//! version stays 1); B2b adds `rescan`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use arc_swap::ArcSwap;

use crate::domain::IndexVersion;
use crate::domain::ports::IndexPort;
use crate::index::{CoreIndex, SideServe, ThumbSlot, ThumbSource};

/// An [`IndexPort`] over a runtime-swappable [`CoreIndex`].
pub struct SwappableIndex {
    current: ArcSwap<CoreIndex>,
    /// The library roots, kept so a rescan can re-scan them.
    roots: Vec<PathBuf>,
    /// The durable state dir (if any), kept so a rescan stays durable.
    state_dir: Option<PathBuf>,
    /// Monotonic swap counter; the catalog version clients key caches on.
    version: AtomicU64,
}

impl SwappableIndex {
    /// Stateless initial scan (tests): mints fresh source uids.
    pub fn scan(roots: Vec<PathBuf>) -> anyhow::Result<Self> {
        let core = CoreIndex::scan(roots.clone())?;
        Ok(Self::from_core(core, roots, None))
    }

    /// Durable initial scan (the real server): identities persist under `state_dir`.
    pub fn scan_with_state(roots: Vec<PathBuf>, state_dir: &Path) -> anyhow::Result<Self> {
        let core = CoreIndex::scan_with_state(roots.clone(), state_dir)?;
        Ok(Self::from_core(core, roots, Some(state_dir.to_path_buf())))
    }

    fn from_core(core: CoreIndex, roots: Vec<PathBuf>, state_dir: Option<PathBuf>) -> Self {
        Self {
            current: ArcSwap::from_pointee(core),
            roots,
            state_dir,
            version: AtomicU64::new(1),
        }
    }

    /// Resolve side file `n` of `(source_uid, album_uid)` in the current snapshot.
    #[must_use]
    pub fn side_file(&self, source_uid: u64, album_uid: u32, n: u32) -> SideServe {
        self.current.load().side_file(source_uid, album_uid, n)
    }

    /// Resolve the thumbnail source for `(source_uid, album_uid)` at `slot`.
    #[must_use]
    pub fn thumb(&self, source_uid: u64, album_uid: u32, slot: ThumbSlot) -> ThumbSource {
        self.current.load().thumb(source_uid, album_uid, slot)
    }

    /// The thumbnail disk-cache directory of the current snapshot, if durable.
    #[must_use]
    pub fn thumb_cache_dir(&self) -> Option<PathBuf> {
        self.current.load().thumb_cache_dir()
    }
}

impl IndexPort for SwappableIndex {
    fn version(&self) -> IndexVersion {
        IndexVersion(self.version.load(Ordering::SeqCst))
    }

    fn index_bytes(&self) -> anyhow::Result<Vec<u8>> {
        self.current.load().index_bytes()
    }

    fn locate(&self, track_id: u32) -> Option<PathBuf> {
        self.current.load().locate(track_id)
    }
}
```

Note: `SideServe`, `ThumbSlot`, `ThumbSource` must be `pub` in `index.rs` (they are, since `thumb`/`side_file` are `pub` and return them). If the compiler reports any OTHER method is called on `services.index` (e.g. the `/v0` handlers use one not listed here), add a matching delegating method that forwards to `self.current.load()` and returns owned data. The compiler enumerates the exact set when Step 4 flips the type alias.

- [ ] **Step 3: wire the module** - in `crates/soul-server/src/lib.rs`, add a documented declaration grouped with the others:
```rust
/// A runtime-swappable `IndexPort` wrapper over `CoreIndex` (rescan/upload).
pub mod swappable;
```

- [ ] **Step 4: flip `AppServices` to the swappable index**
In `crates/soul-server/src/proto/native.rs`, change the type alias:
```rust
pub type AppServices = Services<crate::swappable::SwappableIndex, FsMedia, FileUsers>;
```
Build `soul-server` (`cargo build -p soul-server --all-targets`); the compiler now lists every construction site and any missing delegating method. Fix per Steps 5-7.

- [ ] **Step 5: `run_serve` (bin/soul-server.rs)**
Change `let index = CoreIndex::scan_with_state(cfg.roots.clone(), &cfg.state_dir())?;` to:
```rust
    let index = soul_server::swappable::SwappableIndex::scan_with_state(cfg.roots.clone(), &cfg.state_dir())?;
```
Update the `use` (drop `CoreIndex` if now unused; add `SwappableIndex`). `Services { index, media, users }` is unchanged (it is generic).

- [ ] **Step 6: `test_router` (tests/http.rs)**
Change the `CoreIndex::scan(testdata_dir())` used to build `AppServices` to `soul_server::swappable::SwappableIndex::scan(testdata_dir())` (update imports). No other test logic changes; version is still 1, so every existing assertion (incl. the `409`/skew tests) holds.

- [ ] **Step 7: host test harness**
`crates/soul-player-host/src/remote.rs` (around the `TestServer` builder, ~line 1721) and `crates/soul-player-host/tests/support/mod.rs` construct an `AppServices`-typed `Services` with `CoreIndex::scan(...)`. Change those to `soul_server::swappable::SwappableIndex::scan(...)` (and imports). This is required for host to compile against the new `AppServices`.

- [ ] **Step 8: verify (incl. host), commit**
```
CARGO_TARGET_DIR=E:/soul-target cargo test -p soul-server
CARGO_TARGET_DIR=E:/soul-target cargo clippy -p soul-server --all-targets -- -D warnings
CARGO_TARGET_DIR=E:/soul-target-host cargo clippy --manifest-path crates/soul-player-host/Cargo.toml --all-targets -- -D warnings
cargo fmt -p soul-server
```
All green (soul-server tests unchanged in behavior; host compiles). Then:
```bash
git add crates/soul-server/src/swappable.rs crates/soul-server/src/lib.rs crates/soul-server/Cargo.toml Cargo.lock crates/soul-server/src/proto/native.rs crates/soul-server/src/bin/soul-server.rs crates/soul-server/tests/http.rs crates/soul-player-host/src/remote.rs crates/soul-player-host/tests/support/mod.rs crates/soul-player-host/Cargo.lock
git commit -m "refactor(server): back the index with a runtime-swappable ArcSwap wrapper"
```
(Stage the host `Cargo.lock` too if adding `arc-swap` changed it.)

---

### Task 2 (B2b): `rescan` command + version bump

**Files:**
- Modify: `crates/soul-server/src/index.rs` (`CoreIndex::stamp_version`)
- Modify: `crates/soul-server/src/swappable.rs` (`rescan`)
- Modify: `crates/soul-server/src/command/mod.rs` (`Rescan` variant; `Ctx.rescan`; `required_cap`; `run`)
- Modify: `crates/soul-server/src/command/{users.rs or a new library.rs}` (the `rescan` command fn)
- Modify: `crates/soul-server/src/proto/native.rs` (`admin_command` builds `Ctx.rescan = Some(&state.services.index)`)
- Modify: `crates/soul-server/src/bin/soul-server.rs` (`run_admin` builds `Ctx.rescan = None`)
- Test: `crates/soul-server/tests/http.rs`

**Interfaces:** `SwappableIndex::rescan(&self) -> anyhow::Result<IndexVersion>`; a `Rescan` capability trait the `Ctx` holds; `AdminCommand::Rescan`.

- [ ] **Step 1: `CoreIndex::stamp_version` (index.rs)**
`CoreIndex::thumb`'s cover ETag embeds `self.version` (`cover-v{N}`), so a swapped-in snapshot must carry the new version or the thumbnail cache never invalidates. Add:
```rust
    /// Stamp this index's internal version (used in the cover-thumbnail ETag)
    /// so a rescanned snapshot's cached thumbnails invalidate. Called by
    /// `SwappableIndex` when it swaps a fresh scan in.
    pub fn stamp_version(&self, version: u64) {
        self.version.store(version, std::sync::atomic::Ordering::SeqCst);
    }
```

- [ ] **Step 2: `SwappableIndex::rescan` (swappable.rs)**
Add an inherent method that rebuilds, stamps, stores, and bumps:
```rust
    /// Rebuild the catalog from the configured roots and atomically swap it in,
    /// returning the new version. Durable when this index was created with a
    /// state dir. Readers in flight keep serving the prior snapshot until they
    /// drop it.
    pub fn rescan(&self) -> anyhow::Result<IndexVersion> {
        let fresh = match &self.state_dir {
            Some(dir) => CoreIndex::scan_with_state(self.roots.clone(), dir)?,
            None => CoreIndex::scan(self.roots.clone())?,
        };
        let next = self.version.fetch_add(1, Ordering::SeqCst) + 1;
        fresh.stamp_version(next);
        self.current.store(std::sync::Arc::new(fresh));
        Ok(IndexVersion(next))
    }
```
(Stamp before store so no reader observes a swapped-in snapshot with a stale internal version.)

- [ ] **Step 3: a `Rescan` port + `Ctx.rescan` (command/mod.rs)**
The command layer must not depend on `CoreIndex`/`SwappableIndex` concretely. Add a tiny trait and carry an optional handle (runtime commands are unavailable to the offline CLI):
```rust
/// A handle that can rebuild and hot-swap the served catalog. Present for the
/// HTTP adapter (which owns the live index); `None` for the CLI operator (a
/// rescan needs the running server's in-memory index).
pub trait Rescan: Send + Sync {
    /// Rebuild from the configured roots and swap in, returning the new version.
    fn rescan(&self) -> anyhow::Result<crate::domain::IndexVersion>;
}
```
`impl Rescan for crate::swappable::SwappableIndex { fn rescan(&self) -> ... { SwappableIndex::rescan(self) } }` (put this impl in `swappable.rs`).
Extend `Ctx`:
```rust
    /// A handle to rebuild/hot-swap the catalog; `None` when offline (CLI).
    pub rescan: Option<&'a dyn Rescan>,
```
Add the variant to `AdminCommand`:
```rust
    /// Rebuild the library index from its configured roots (runtime only).
    Rescan,
```
`required_cap`: `AdminCommand::Rescan => Capability::LibraryManage` (add an arm; the existing user arms stay `UsersManage`). `run`: `AdminCommand::Rescan => library::rescan(ctx)`.

- [ ] **Step 4: the `rescan` command fn**
Add (in `command/users.rs` or a new `command/library.rs` module - prefer a new `library.rs` for the non-user command, and `mod library;` + `use`):
```rust
pub(super) fn rescan(ctx: &Ctx) -> Result<CommandOutput, CommandError> {
    let Some(rescan) = ctx.rescan else {
        return Err(CommandError::BadRequest(
            "rescan requires a running server (not available from the CLI)".into(),
        ));
    };
    let version = rescan.rescan().map_err(CommandError::Other)?;
    Ok(CommandOutput::Rescanned { index_version: version.0 })
}
```
Add a `CommandOutput::Rescanned { index_version: u64 }` variant (documented).

- [ ] **Step 5: adapters supply `Ctx.rescan`**
- `native.rs admin_command`: `rescan: Some(&state.services.index)` (the `SwappableIndex` behind the `Arc<AppServices>`; it implements `Rescan`). Keep `actor`/`users` as they are.
- `bin run_admin`: `rescan: None`. Also update the command-layer unit tests' `Ctx { .. }` to add `rescan: None` (user-command tests do not use it).

- [ ] **Step 6: tests (http.rs)**
```rust
#[tokio::test]
async fn admin_rescan_bumps_the_index_version() {
    let (router, _dir, _services, _signer) = test_router();
    let token = login(&router).await; // All -> has library:manage
    let before = /* GET /v0/index, read X-Soul-Index-Version header */;
    let resp = admin_command(&router, &token, serde_json::json!({ "command": "rescan" })).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let after = /* GET /v0/index again, read the header */;
    assert!(after > before, "rescan must bump the served index version");
}

#[tokio::test]
async fn admin_rescan_forbidden_without_library_manage() {
    let (router, _dir, services, _signer) = test_router();
    services.users.add_user("member", "pw", &[soul_server::capability::Capability::Stream]).unwrap();
    let token = login_as(&router, "member", "pw").await;
    let resp = admin_command(&router, &token, serde_json::json!({ "command": "rescan" })).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}
```
(Read the `X-Soul-Index-Version` response header from `/v0/index`; reuse the header constant/pattern already used by the existing skew tests.)

- [ ] **Step 7: verify (incl. host), commit**
Same four commands as B2a Step 8, then:
```bash
git add crates/soul-server/src/index.rs crates/soul-server/src/swappable.rs crates/soul-server/src/command/mod.rs crates/soul-server/src/command/library.rs crates/soul-server/src/command/users.rs crates/soul-server/src/proto/native.rs crates/soul-server/src/bin/soul-server.rs crates/soul-server/tests/http.rs
git commit -m "feat(server): rescan admin command hot-swaps the index and bumps the version"
```

---

## Self-Review
- B2a is a behavior-preserving refactor: version stays 1, handlers unchanged (the 5 called methods all return owned data, delegated to the loaded snapshot), existing tests pass as-is; only construction sites + the host harness change.
- B2b adds the swap: `rescan` rebuilds + stamps the snapshot's internal version (so the cover-thumbnail ETag invalidates) + bumps the swap counter; the `/v0` skew/ETag machinery now sees a changing version. Rescan requires `library:manage`; it is runtime-only (`Ctx.rescan = None` on the CLI yields a clear BadRequest).
- Host impact is explicit (its test harness builds `AppServices`); the host-clippy check is in every task's verify.
- Deferred: upload (B4), roots management (B3), metrics/status (B5), the requested-scope narrowing, and the authz-hardening TOCTOU follow-up.
- Type consistency: `SwappableIndex` implements `IndexPort` (so `Services`'s domain methods work) and exposes `side_file`/`thumb`/`thumb_cache_dir`; `AppServices` alias updated once; `Rescan` trait + `Ctx.rescan` + `CommandOutput::Rescanned` names consistent across command/adapters.
