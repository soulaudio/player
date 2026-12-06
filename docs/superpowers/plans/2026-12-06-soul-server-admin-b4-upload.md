# soul-server admin, Phase B4: audio upload (implementation plan)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development. Steps use checkbox (`- [ ]`) syntax.

**Goal:** Let an authorized operator upload an audio file into a managed library root, which is then scanned into the live catalog, over HTTP (and place a local file via the CLI).

**Architecture:** An `AdminCommand::Upload { source, root }` ingests the file at `source` into a target root (one of the managed roots): validate (is-file, audio extension, size cap, sanitized plain filename, no clobber), move it in, fsync, then rescan. The HTTP adapter `POST /admin/api/upload` (multipart) streams the uploaded bytes to a temp file under a size cap, then runs the command; the CLI `admin upload <file>` runs it on a local path. **B4a** builds the command + ingest + CLI; **B4b** adds the multipart endpoint.

**Security (this is the sensitive slice):** the `source` field is `#[serde(skip)]` so a `/admin/api/command` JSON body can NOT make the server ingest an arbitrary server-side path (the multipart endpoint and the CLI set `source` in Rust). The destination is `target_root.join(sanitized_filename)` where the filename is reduced to `Path::file_name()` (no directory components, rejecting `.`/`..`/empty), so no path traversal out of the root. The target root must be one of the managed roots. A size cap bounds disk use.

**Base branch:** `feat/soul-server-admin-b4` off post-B3 `origin/main`.

## Global Constraints
- Edition 2024; `#![deny(missing_docs)]`. No em-dashes. Conventional Commits, no attribution trailers. `CARGO_TARGET_DIR=E:/soul-target`.
- **Verify the HOST workspace before every push** (`AppState`/command/`Ctx` changes ripple to the host harness): `CARGO_TARGET_DIR=E:/soul-target-host cargo clippy --manifest-path crates/soul-player-host/Cargo.toml --all-targets -- -D warnings`.
- Do not modify `FileUsers::verify`/`Signer::verify`. Stage only named files (untracked `app/rune/`, `err.txt` never staged).
- B4b enables the `axum` `multipart` feature (a feature flag on an existing dep, not a new crate). No other new deps.
- Size cap constant: `const MAX_UPLOAD_BYTES: u64 = 2 * 1024 * 1024 * 1024;` (2 GiB) in one place, used by both the command's metadata check and the multipart stream cap. (A config knob is deferred.)

---

### Task 1 (B4a): the `Upload` command + ingest + CLI

**Files:**
- Modify: `crates/soul-server/src/command/mod.rs` (`Upload` variant; `required_cap`; `run`; `CommandOutput::Uploaded`; the `MAX_UPLOAD_BYTES` const + an audio-extension allowlist, or put them in library.rs)
- Modify: `crates/soul-server/src/command/library.rs` (the `upload` fn + helpers)
- Modify: `crates/soul-server/src/bin/soul-server.rs` (`admin upload` dispatches; `render` handles `Uploaded`)
- Test: `crates/soul-server/src/command/library.rs` (unit tests with real temp dirs)

- [ ] **Step 1: enum + output (command/mod.rs)**
Add the variant (note the `#[serde(skip)]` on `source` and the clap positional):
```rust
    /// Ingest an audio file into a managed library root, then rescan. The
    /// source path is set by the adapter (a spooled upload) or the CLI; it is
    /// never taken from an HTTP JSON body (`#[serde(skip)]`), so a `/command`
    /// caller cannot make the server ingest an arbitrary server-side path.
    Upload {
        /// The file to ingest (a CLI path, or a spooled upload temp file).
        #[serde(skip)]
        source: std::path::PathBuf,
        /// The target root (must be one of the managed roots). Defaults to the
        /// first managed root when omitted.
        #[arg(long = "root")]
        #[serde(default)]
        root: Option<std::path::PathBuf>,
    },
```
`required_cap`: add `AdminCommand::Upload { .. } => Capability::LibraryUpload` (its own arm; roots/rescan stay `LibraryManage`, user commands `UsersManage`). `run`: `AdminCommand::Upload { source, root } => library::upload(ctx, &source, root.as_deref())`. Add:
```rust
/// Successful upload: where the file landed and the new index version (when a
/// live rescan ran).
    Uploaded {
        /// The path the file was stored at.
        path: std::path::PathBuf,
        /// The new index version if a live rescan ran, else `None` (CLI: applies on restart).
        index_version: Option<u64>,
    },
```
to `CommandOutput`.

- [ ] **Step 2: ingest logic (command/library.rs)**
```rust
use std::path::{Path, PathBuf};

/// Upload size cap (2 GiB), enforced by both the ingest metadata check and the
/// multipart stream.
pub const MAX_UPLOAD_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Audio file extensions the server accepts for upload (lowercased, no dot).
/// Kept deliberately in sync with what the importer can index.
const AUDIO_EXTS: &[&str] = &[
    "flac", "mp3", "wav", "ogg", "opus", "m4a", "aac", "aiff", "aif", "wv", "ape", "alac", "dsf", "dff",
];

fn is_audio_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .is_some_and(|e| AUDIO_EXTS.contains(&e.as_str()))
}

/// `upload`: ingest `source` into a managed root, then rescan.
pub(super) fn upload(ctx: &Ctx, source: &Path, root: Option<&Path>) -> Result<CommandOutput, CommandError> {
    let Some(roots) = ctx.roots else {
        return Err(CommandError::BadRequest("roots store unavailable".into()));
    };
    let managed = roots.list();

    // Resolve + validate the target root (must be a managed root).
    let target = match root {
        Some(r) => {
            if !managed.iter().any(|m| m == r) {
                return Err(CommandError::BadRequest(format!("not a managed root: {}", r.display())));
            }
            r.to_path_buf()
        }
        None => managed.into_iter().next().ok_or_else(|| {
            CommandError::BadRequest("no library roots configured".into())
        })?,
    };

    // Validate the source file.
    if !source.is_file() {
        return Err(CommandError::BadRequest("upload source is not a file".into()));
    }
    if !is_audio_ext(source) {
        return Err(CommandError::BadRequest("unsupported file type".into()));
    }
    let size = std::fs::metadata(source).map_err(|e| CommandError::Other(e.into()))?.len();
    if size > MAX_UPLOAD_BYTES {
        return Err(CommandError::BadRequest("file too large".into()));
    }

    // Reduce the name to a single component (no traversal) and build the dest.
    let name = source.file_name().and_then(|n| n.to_str()).map(str::to_string);
    let Some(name) = name.filter(|n| !n.is_empty() && n != "." && n != "..") else {
        return Err(CommandError::BadRequest("invalid file name".into()));
    };
    let dest = target.join(&name);
    if dest.exists() {
        return Err(CommandError::Conflict(format!("a file named {name} already exists in the root")));
    }

    // Move the file in (rename within a fs, else copy), fsync it.
    place_file(source, &dest).map_err(CommandError::Other)?;

    // Rescan live if a handle is present (HTTP); the CLI applies it on restart.
    let index_version = match ctx.rescan {
        Some(rescan) => Some(rescan.rescan(roots).map_err(CommandError::Other)?.0),
        None => None,
    };
    Ok(CommandOutput::Uploaded { path: dest, index_version })
}

/// Move `source` to `dest`: a rename when possible, else copy + fsync + remove
/// the source. Fsyncs the destination file so the bytes are durable before the
/// rescan indexes it.
fn place_file(source: &Path, dest: &Path) -> anyhow::Result<()> {
    if std::fs::rename(source, dest).is_err() {
        std::fs::copy(source, dest)?;
        let _ = std::fs::remove_file(source);
    }
    let f = std::fs::File::open(dest)?;
    f.sync_all()?;
    Ok(())
}
```
Note: the live rescan reads the roots from `ctx.roots` (the `&dyn RootsPort`), consistent with B3's lock-safe rescan.

- [ ] **Step 3: CLI (bin/soul-server.rs)**
`admin upload <source> [--root <root>]` is just the `Upload` variant via clap (`source` positional, `--root` optional). Confirm the `Admin` subcommand picks it up (it derives from `AdminCommand`). Add a `render` arm:
```rust
        CommandOutput::Uploaded { path, index_version } => match index_version {
            Some(v) => println!("uploaded {} (index version {v})", path.display()),
            None => println!("uploaded {} (restart or rescan to index it)", path.display()),
        },
```

- [ ] **Step 4: tests (library.rs)**
Add unit tests with real temp dirs + a `MutFakeRoots`/`FakeRoots` returning a tempdir root, and a `FakeRescan`:
- upload a small `.flac` (fake bytes) with an existing source temp file into a root -> `Uploaded`, the file is in the root, a rescan handle was called (version Some).
- a non-audio extension (`.txt`) -> BadRequest.
- an oversized file (fake metadata is hard; instead test a `.flac` just under the cap trivially passes; skip a real 2GiB test - cap is covered structurally + in the multipart test).
- a `root` not in the managed set -> BadRequest.
- a dest that already exists -> Conflict.
- source that does not exist -> BadRequest.
- `ctx.rescan = None` (CLI) -> `Uploaded { index_version: None }`, file still placed.

- [ ] **Step 5: verify (incl host), commit**
```
CARGO_TARGET_DIR=E:/soul-target cargo test -p soul-server
CARGO_TARGET_DIR=E:/soul-target cargo clippy -p soul-server --all-targets -- -D warnings
CARGO_TARGET_DIR=E:/soul-target-host cargo clippy --manifest-path crates/soul-player-host/Cargo.toml --all-targets -- -D warnings
cargo fmt -p soul-server
```
```bash
git commit -m "feat(server): upload admin command ingests audio into a managed root"
```

---

### Task 2 (B4b): `POST /admin/api/upload` multipart endpoint

**Files:**
- Modify: `crates/soul-server/Cargo.toml` (`axum` `multipart` feature)
- Modify: `crates/soul-server/src/proto/native.rs` (the handler + route)
- Test: `crates/soul-server/tests/http.rs`

- [ ] **Step 1: enable the feature**
`crates/soul-server/Cargo.toml`: change `axum = "0.7"` to `axum = { version = "0.7", features = ["multipart"] }`.

- [ ] **Step 2: the handler + route (native.rs)**
```rust
use axum::extract::Multipart;

/// `POST /admin/api/upload` (multipart/form-data): ingest an uploaded audio
/// file into a managed root. Requires the `library:upload` capability. The
/// file field's name is reduced to a bare filename before use; the bytes are
/// streamed to a temp file under a size cap; then the `Upload` command places
/// and indexes it. The temp file is removed on any failure.
async fn upload(State(state): State<AppState>, auth: Authed, mut multipart: Multipart) -> Response {
    if !Capability::grants(&auth.caps, Capability::LibraryUpload) {
        return command_error_response(&CommandError::Forbidden(
            "requires capability library:upload".into(),
        ));
    }

    // Find the file field and an optional `root` text field.
    let mut root: Option<PathBuf> = None;
    let mut spooled: Option<(PathBuf, tempfile::TempDir)> = None;
    loop {
        let field = match multipart.next_field().await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(_) => return command_error_response(&CommandError::BadRequest("malformed multipart".into())),
        };
        match field.name() {
            Some("root") => {
                let text = field.text().await.unwrap_or_default();
                if !text.is_empty() { root = Some(PathBuf::from(text)); }
            }
            Some("file") => {
                // Reduce the client filename to a single safe component.
                let name = field.file_name()
                    .map(|n| std::path::Path::new(n).file_name().and_then(|c| c.to_str()).unwrap_or("").to_string())
                    .filter(|n| !n.is_empty() && n != "." && n != "..");
                let Some(name) = name else {
                    return command_error_response(&CommandError::BadRequest("missing or invalid file name".into()));
                };
                // Stream to a temp dir file named `name`, capped at MAX_UPLOAD_BYTES.
                match spool_capped(field, &name).await {
                    Ok(pair) => spooled = Some(pair),
                    Err(resp) => return resp,
                }
            }
            _ => { let _ = field.bytes().await; } // drain unknown fields
        }
    }

    let Some((source, _tmp)) = spooled else {
        return command_error_response(&CommandError::BadRequest("no file field".into()));
    };

    // Run the Upload command off the async worker (the move + rescan block).
    let services = state.services.clone();
    let roots = state.roots.clone();
    let cmd = AdminCommand::Upload { source, root };
    let result = tokio::task::spawn_blocking(move || {
        let ctx = Ctx {
            users: &services.users,
            actor: Actor::Operator, // cap already checked above; the adapter is trusted here
            rescan: Some(&services.index),
            roots: Some(roots.as_ref()),
        };
        cmd.run(&ctx)
    }).await;
    // `_tmp` (the TempDir) is dropped here, cleaning the spooled file after the move.
    match result {
        Ok(Ok(output)) => (StatusCode::OK, Json(output)).into_response(),
        Ok(Err(e)) => command_error_response(&e),
        Err(_) => command_error_response(&CommandError::Other(anyhow::anyhow!("upload task failed"))),
    }
}
```
Add a helper that streams a multipart field to a capped temp file:
```rust
/// Stream `field` to a fresh temp dir as `name`, aborting with 413 if it
/// exceeds `MAX_UPLOAD_BYTES`. Returns the spooled path and its owning TempDir
/// (kept alive until the caller finishes moving the file out).
async fn spool_capped(mut field: axum::extract::multipart::Field<'_>, name: &str) -> Result<(PathBuf, tempfile::TempDir), Response> {
    use tokio::io::AsyncWriteExt;
    let dir = tempfile::tempdir().map_err(|e| command_error_response(&CommandError::Other(e.into())))?;
    let path = dir.path().join(name);
    let mut file = tokio::fs::File::create(&path).await.map_err(|e| command_error_response(&CommandError::Other(e.into())))?;
    let mut total: u64 = 0;
    loop {
        match field.chunk().await {
            Ok(Some(chunk)) => {
                total += chunk.len() as u64;
                if total > crate::command::MAX_UPLOAD_BYTES {
                    return Err((StatusCode::PAYLOAD_TOO_LARGE, "file too large").into_response());
                }
                if file.write_all(&chunk).await.is_err() {
                    return Err(command_error_response(&CommandError::Other(anyhow::anyhow!("write failed"))));
                }
            }
            Ok(None) => break,
            Err(_) => return Err(command_error_response(&CommandError::BadRequest("upload stream error".into()))),
        }
    }
    if file.flush().await.is_err() {
        return Err(command_error_response(&CommandError::Other(anyhow::anyhow!("flush failed"))));
    }
    Ok((path, dir))
}
```
Register the route in `router()`: `.route("/admin/api/upload", post(upload))`. Export `MAX_UPLOAD_BYTES` from the command module (`pub const`) so native.rs can reference it. Confirm `tempfile` is available to the lib (it is a dev-dep today - MOVE it to a normal dependency, since the upload handler uses it in non-test code; that is a dependency change, note it and update Cargo.toml + run cargo to update the lockfiles). Confirm `tokio` has the `fs`/`io-util` features for `tokio::fs`/`AsyncWriteExt` (add them to the `tokio` features list if missing).

- [ ] **Step 3: tests (http.rs)**
Build a multipart body by hand (or via a small helper) and POST it:
- a `library:upload`-capped token uploads a tiny `.flac` (a few bytes) -> 200 `Uploaded`, and the index version increased (GET `/v0/index` ETag before/after); the file exists under the test root.
- a token WITHOUT `library:upload` (e.g. stream-only) -> 403.
- a part whose filename is `../../evil.flac` lands as `evil.flac` inside the root (traversal stripped), not outside it.
- (size cap: a structural assert is enough; a 2 GiB test is impractical - optionally temporarily lower the cap via a test-only path if clean, else skip and rely on the code review).

- [ ] **Step 4: verify (incl host), commit**
Same four verify commands, then:
```bash
git commit -m "feat(server): POST /admin/api/upload streams a capped multipart ingest"
```

---

## Self-Review
- Security: `source` is `#[serde(skip)]` (no `/command` path injection); filename reduced to `file_name()` (no traversal, confirmed by the `../../evil.flac` test); target must be a managed root; size capped on the stream (413) and re-checked on metadata; temp file in a `TempDir` dropped after the move (cleanup on every path); `place_file` fsyncs before the rescan indexes it.
- The upload runs off the tokio worker via `spawn_blocking` (the move + rescan block), consistent with B2/B3.
- Cap gate: `library:upload`; CLI operator places a local file (rescan applies on restart). No new crate (axum `multipart` feature + promoting `tempfile` to a normal dep + tokio `fs` feature).
- Deferred: a config knob for the size cap and upload root; content sniffing beyond extension; dedup/replace semantics; per-user upload quotas.
- Type consistency: `AdminCommand::Upload`, `CommandOutput::Uploaded`, `MAX_UPLOAD_BYTES` (pub, shared), `library::upload`, and the native handler/helper names are consistent; the handler builds `Ctx` with the same fields B3 established (users/actor/rescan/roots).

## Final review
After both tasks, dispatch a security-focused whole-slice review (path traversal, size-cap bypass, serde injection via `/command`, temp cleanup on error paths, fsync-before-index, and that an upload cannot write outside a managed root).
