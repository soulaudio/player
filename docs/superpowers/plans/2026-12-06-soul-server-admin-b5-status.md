# soul-server admin, Phase B5: status + metrics (implementation plan)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development. Steps use checkbox (`- [ ]`) syntax.

**Goal:** A `status` admin command reporting server version, user/root counts, and (over HTTP) live uptime + `/v0` request count + bytes served.

**Architecture:** A `Metrics` struct (a start `Instant` + two `AtomicU64` counters) created inside `AppState::new` (no constructor-signature change). The `/v0` media path increments the request counter (in the shared `StreamAuthed` extractor) and bytes served (in the `track`/`side` handlers, by the response length). The `Status` command reads user/root counts from the stores (always available, incl. CLI) plus a metrics snapshot when present (HTTP only); the output carries the live fields as `Option` so the CLI still shows the static parts.

**Base branch:** `feat/soul-server-admin-b5` off post-B4 `origin/main` (129db24).

## Global Constraints
- Edition 2024; `#![deny(missing_docs)]`. No em-dashes. Conventional Commits, no attribution trailers. `CARGO_TARGET_DIR=E:/soul-target`.
- **Verify the HOST workspace before push.** Do not touch `verify`/`Signer::verify`. No new deps. Stage only named files.

---

### Task 1: Metrics + Status command (single task)

**Files:**
- Create: `crates/soul-server/src/metrics.rs`
- Modify: `crates/soul-server/src/lib.rs` (documented `pub mod metrics;`, alphabetical)
- Modify: `crates/soul-server/src/proto/native.rs` (`AppState.metrics`; increment in `StreamAuthed` + `track`/`side`; `admin_command` sets `Ctx.metrics`)
- Modify: `crates/soul-server/src/command/mod.rs` (`Ctx.metrics`; `Status` variant; `required_cap`; `run`; `CommandOutput::Status`)
- Modify: `crates/soul-server/src/command/library.rs` (the `status` fn)
- Modify: `crates/soul-server/src/bin/soul-server.rs` (`run_admin` sets `Ctx.metrics: None`; `render` handles `Status`)
- Test: `crates/soul-server/tests/http.rs` + unit tests

- [ ] **Step 1: `Metrics` (metrics.rs)**
```rust
//! Lightweight in-process server metrics: uptime plus `/v0` request and
//! bytes-served counters. Read via the `status` admin command.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// Process-lifetime counters for the server.
pub struct Metrics {
    started: Instant,
    v0_requests: AtomicU64,
    bytes_served: AtomicU64,
}

/// A point-in-time read of [`Metrics`].
#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct MetricsSnapshot {
    /// Seconds since the server started.
    pub uptime_secs: u64,
    /// Count of authenticated `/v0` media requests served.
    pub v0_requests: u64,
    /// Total bytes of track/side response bodies served.
    pub bytes_served: u64,
}

impl Metrics {
    /// Start fresh counters, stamping the start instant now.
    #[must_use]
    pub fn new() -> Self {
        Self { started: Instant::now(), v0_requests: AtomicU64::new(0), bytes_served: AtomicU64::new(0) }
    }
    /// Count one `/v0` media request.
    pub fn record_request(&self) {
        self.v0_requests.fetch_add(1, Ordering::Relaxed);
    }
    /// Add `n` bytes to the served total.
    pub fn record_bytes(&self, n: u64) {
        self.bytes_served.fetch_add(n, Ordering::Relaxed);
    }
    /// A consistent-enough snapshot (the counters are independent atomics; a
    /// snapshot may straddle a concurrent update by one request, which is fine
    /// for coarse operational metrics).
    #[must_use]
    pub fn snapshot(&self) -> MetricsSnapshot {
        MetricsSnapshot {
            uptime_secs: self.started.elapsed().as_secs(),
            v0_requests: self.v0_requests.load(Ordering::Relaxed),
            bytes_served: self.bytes_served.load(Ordering::Relaxed),
        }
    }
}

impl Default for Metrics {
    fn default() -> Self { Self::new() }
}
```
`pub mod metrics;` (documented) in lib.rs, alphabetical (after `media`, before `proto`).

- [ ] **Step 2: `AppState.metrics` + instrument `/v0` (native.rs)**
- Add `pub metrics: std::sync::Arc<crate::metrics::Metrics>,` to `AppState`; in `AppState::new`, set `metrics: Arc::new(crate::metrics::Metrics::new())` (created internally like `code_store`/`throttle` - NO new `new` param, so no caller changes).
- In the `StreamAuthed` extractor's `from_request_parts`, after the stream-cap check passes, `state.metrics.record_request();` (counts every authed `/v0` media request: index/track/side/thumb).
- In the `track` and `side` handlers, when a body of known length is served, `state.metrics.record_bytes(len)` (use the response length / range length already computed). (Skip thumb - its size varies with decode; requests still count.)

- [ ] **Step 3: `Ctx.metrics` + `Status` command (command/mod.rs)**
- `Ctx` gains `/// A metrics handle; `None` offline (CLI).` then `pub metrics: Option<&'a crate::metrics::Metrics>,`.
- `AdminCommand::Status` variant (no fields). `required_cap(Status) = Capability::LibraryManage` (group with Rescan/Roots). `run`: `AdminCommand::Status => library::status(ctx)`.
- `CommandOutput::Status`:
```rust
    Status {
        /// The server crate version.
        version: String,
        /// Number of users.
        user_count: usize,
        /// Number of managed roots (if the roots store is available).
        root_count: Option<usize>,
        /// Live metrics (present only when served by a running server).
        metrics: Option<crate::metrics::MetricsSnapshot>,
    },
```

- [ ] **Step 4: `library::status` (library.rs)**
```rust
pub(super) fn status(ctx: &Ctx) -> Result<CommandOutput, CommandError> {
    Ok(CommandOutput::Status {
        version: crate::version().to_string(),
        user_count: ctx.users.list().len(),
        root_count: ctx.roots.map(|r| r.list().len()),
        metrics: ctx.metrics.map(|m| m.snapshot()),
    })
}
```

- [ ] **Step 5: adapters + render**
- `admin_command` (native.rs): add `metrics: Some(&state.metrics)` to the `Ctx` it builds (clone the `Arc<Metrics>` into the spawn_blocking closure alongside `services`/`roots`).
- `run_admin` (bin): add `metrics: None` to its `Ctx`. Update every other `Ctx { .. }` literal (command/library unit tests) with `metrics: None` (compiler lists them).
- `render` (bin): add a `Status { .. }` arm printing version, user/root counts, and (if `metrics` Some) uptime/requests/bytes.

- [ ] **Step 6: tests**
- unit (library.rs): `status` with `metrics: None` -> `Status { metrics: None, version, user_count, root_count: Some(..) }`; with a `Metrics` handle -> `metrics: Some(..)`.
- http (http.rs): a `library:manage` token GETs status via `POST /admin/api/command {"command":"status"}` -> 200, body has `version` and a `metrics` object; after a couple of `/v0/index` or `/v0/track` reads, `v0_requests` is > 0 (prove instrumentation). A stream-only token -> 403.

- [ ] **Step 7: verify (incl host), commit**
```
CARGO_TARGET_DIR=E:/soul-target cargo test -p soul-server
CARGO_TARGET_DIR=E:/soul-target cargo clippy -p soul-server --all-targets -- -D warnings
CARGO_TARGET_DIR=E:/soul-target-host cargo clippy --manifest-path crates/soul-player-host/Cargo.toml --all-targets -- -D warnings
cargo fmt -p soul-server
```
```bash
git commit -m "feat(server): status admin command with uptime and v0 metrics"
```

## Self-Review
- Metrics created inside `AppState::new` (no signature change -> no bin/test/host ripple beyond the `Ctx.metrics` field). `Ctx.metrics` is `Option` (CLI None), so `status` still reports version + counts offline; live metrics only over HTTP. Request counter in the one shared extractor; bytes in track/side. `Relaxed` ordering is fine for coarse counters. Cap = `library:manage`.
- Deferred: per-endpoint breakdown, thumb byte accounting, a Prometheus `/metrics` scrape endpoint (a `/admin/api/command` status is enough for now; no new dep).
- Type consistency: `Metrics`/`MetricsSnapshot`, `Ctx.metrics: Option<&Metrics>`, `CommandOutput::Status`, `AppState.metrics`, consistent across metrics.rs/command/native/bin/tests.
