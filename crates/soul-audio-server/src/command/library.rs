//! Per-command logic for the library (non-user) admin commands. Mirrors
//! [`super::users`]: each function takes the shared [`Ctx`](super::Ctx) and
//! returns a [`CommandOutput`](super::CommandOutput) or a
//! [`CommandError`](super::CommandError); [`AdminCommand::run`](super::AdminCommand::run)
//! is the only caller.

use std::path::{Path, PathBuf};

use crate::command::{CommandError, CommandOutput, Ctx};

/// Upload size cap (2 GiB), enforced by both the ingest metadata check and the
/// multipart stream.
pub const MAX_UPLOAD_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Audio file extensions the server accepts for upload (lowercased, no dot).
/// Kept deliberately in sync with what the importer can index.
const AUDIO_EXTS: &[&str] = &[
    "flac", "mp3", "wav", "ogg", "opus", "m4a", "aac", "aiff", "aif", "wv", "ape", "alac", "dsf",
    "dff",
];

/// Non-audio companion files accepted alongside audio on upload, so a whole
/// album folder can be ingested intact: cover art / scans / booklets, synced
/// lyrics, and cue sheets (lowercased, no dot). The indexer only picks up audio;
/// these just live next to the tracks, where the cover endpoint and the player
/// read sidecar art and lyrics. `jxl` (JPEG XL) and `tiff`/`pdf` are here
/// because real rips store scans and booklets in them. Kept to media
/// companions on purpose: an allowlist, not "anything" (no `.log`/`.txt`/
/// `.json` tool sidecars).
const COMPANION_EXTS: &[&str] = &[
    "jpg", "jpeg", "png", "webp", "gif", "bmp", "jxl", "tiff", "tif", "pdf", "lrc", "cue",
];

/// Whether `path`'s extension (case-insensitive) is in `list`.
fn ext_in(path: &Path, list: &[&str]) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .is_some_and(|e| list.contains(&e.as_str()))
}

/// Whether `path`'s extension (case-insensitive) is in [`AUDIO_EXTS`]. Used by
/// the folder browser to flag which entries are playable tracks (companions are
/// not), so it stays audio-only even though uploads accept more.
pub(crate) fn is_audio_ext(path: &Path) -> bool {
    ext_in(path, AUDIO_EXTS)
}

/// Whether `path`'s extension is one the server accepts for upload: an audio
/// file ([`is_audio_ext`]) or a recognized companion ([`COMPANION_EXTS`]).
/// `pub(crate)` so the HTTP adapter (`proto::native`) can pre-check an upload's
/// filename before spooling its body, reusing this same allowlist rather than
/// duplicating it.
pub(crate) fn is_uploadable_ext(path: &Path) -> bool {
    is_audio_ext(path) || ext_in(path, COMPANION_EXTS)
}

/// Whether `name` contains a character that is a surprising on-disk entry
/// rather than a genuine traversal: an NTFS alternate-data-stream colon
/// (`:`, since a bare file name is never a Windows drive letter), or any
/// ASCII control character. `pub(crate)` so the HTTP adapter
/// (`proto::native`) can reject these in the client-supplied filename before
/// ever using it to create a spooled temp file, in addition to this module's
/// own re-check once the name is finalized for placement.
pub(crate) fn has_unsafe_filename_chars(name: &str) -> bool {
    name.contains(':') || name.chars().any(|c| c.is_control())
}

/// `rescan`: rebuild the library index from the managed roots store and
/// hot-swap it in. Runtime-only: the CLI operator has no live index to
/// rebuild, so a `Ctx` without a [`Rescan`](super::Rescan) handle is a clean
/// `400`; likewise a `Ctx` without a roots store.
pub(super) fn rescan(ctx: &Ctx) -> Result<CommandOutput, CommandError> {
    let Some(roots) = ctx.roots else {
        return Err(CommandError::BadRequest("roots store unavailable".into()));
    };
    let Some(rescan) = ctx.rescan else {
        return Err(CommandError::BadRequest(
            "rescan requires a running server (not available from the CLI)".into(),
        ));
    };
    let version = rescan.rescan(roots).map_err(CommandError::Other)?;
    Ok(CommandOutput::Rescanned {
        index_version: version.0,
    })
}

/// `roots-list`: the current authoritative roots, in order.
pub(super) fn roots_list(ctx: &Ctx) -> Result<CommandOutput, CommandError> {
    let Some(roots) = ctx.roots else {
        return Err(CommandError::BadRequest("roots store unavailable".into()));
    };
    Ok(CommandOutput::Roots {
        roots: roots.list(),
    })
}

/// `roots-add`: add `path` to the managed roots store (409 if already
/// present), then [`maybe_rescan`].
pub(super) fn roots_add(ctx: &Ctx, path: PathBuf) -> Result<CommandOutput, CommandError> {
    let Some(roots) = ctx.roots else {
        return Err(CommandError::BadRequest("roots store unavailable".into()));
    };
    // Validate BEFORE touching the store: core's library scan `canonicalize`s
    // every root and errors on one that is not a directory (typo'd/missing/a
    // file), so persisting a bad path here would brick every later rescan.
    if !path.is_dir() {
        return Err(CommandError::BadRequest(format!(
            "not a directory: {}",
            path.display()
        )));
    }
    if !roots.add(path).map_err(CommandError::Other)? {
        return Err(CommandError::Conflict("root already present".into()));
    }
    maybe_rescan(ctx, roots)
}

/// `roots-remove`: remove `path` from the managed roots store (404 if absent),
/// then [`maybe_rescan`].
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
fn maybe_rescan(
    ctx: &Ctx,
    roots: &dyn crate::roots::RootsPort,
) -> Result<CommandOutput, CommandError> {
    if let Some(rescan) = ctx.rescan {
        // Pass the roots SOURCE, not a pre-captured list: `rescan` reads the
        // authoritative roots itself under its serialization lock, so two
        // concurrent roots mutations can never race a stale, smaller list into
        // the swap.
        rescan.rescan(roots).map_err(CommandError::Other)?;
    }
    Ok(CommandOutput::Roots {
        roots: roots.list(),
    })
}

/// `upload`: ingest `source` into a managed root, then rescan.
pub(super) fn upload(
    ctx: &Ctx,
    source: &Path,
    root: Option<&Path>,
    subpath: Option<&Path>,
    do_rescan: bool,
) -> Result<CommandOutput, CommandError> {
    let Some(roots) = ctx.roots else {
        return Err(CommandError::BadRequest("roots store unavailable".into()));
    };
    let managed = roots.list();

    // Resolve + validate the target root (must be a managed root). Compared
    // via `normalized_root`, the same component-wise, case-folded-on-Windows
    // equivalence the roots store and scanner use, not a raw path compare, so
    // a non-canonical spelling of a real managed root is accepted here too.
    let target = match root {
        Some(r) => {
            let want = crate::index::normalized_root(r);
            if !managed
                .iter()
                .any(|m| crate::index::normalized_root(m) == want)
            {
                return Err(CommandError::BadRequest(format!(
                    "not a managed root: {}",
                    r.display()
                )));
            }
            r.to_path_buf()
        }
        None => managed
            .into_iter()
            .next()
            .ok_or_else(|| CommandError::BadRequest("no library roots configured".into()))?,
    };

    // Validate the source file. A single `metadata()` call drives both the
    // file-type and size checks (a missing source also lands here, as an
    // `Err`, and is reported the same as a non-file: "not a file").
    let Ok(meta) = std::fs::metadata(source) else {
        return Err(CommandError::BadRequest(
            "upload source is not a file".into(),
        ));
    };
    if !meta.is_file() {
        return Err(CommandError::BadRequest(
            "upload source is not a file".into(),
        ));
    }
    if !is_uploadable_ext(source) {
        return Err(CommandError::BadRequest("unsupported file type".into()));
    }
    if meta.len() > MAX_UPLOAD_BYTES {
        return Err(CommandError::BadRequest("file too large".into()));
    }

    // Reduce the name to a single component (no traversal) and build the dest.
    let name = source
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_string);
    let Some(name) = name.filter(|n| !n.is_empty() && n != "." && n != "..") else {
        return Err(CommandError::BadRequest("invalid file name".into()));
    };
    // Reject an NTFS alternate-data-stream colon or a control character: not
    // an escape (the name is already a single component), but a surprising
    // on-disk entry otherwise. The HTTP adapter checks this too, before ever
    // spooling a temp file under such a name; this re-check also covers the
    // CLI path, which never goes through the HTTP adapter.
    if has_unsafe_filename_chars(&name) {
        return Err(CommandError::BadRequest("invalid file name".into()));
    }
    // Resolve the optional subfolder under the target root and ensure it
    // exists. `resolve_subdir` rejects any path that is not a plain relative
    // descent (no `..`, no absolute/prefix), so the destination can never
    // escape the managed root.
    // The root's own path, for a clear error if it turns out not to be
    // writable (captured before `target` is moved into `dest_dir`).
    let root_display = target.display().to_string();
    let dest_dir = match subpath {
        None => target,
        Some(sub) => resolve_subdir(&target, sub)?,
    };
    std::fs::create_dir_all(&dest_dir).map_err(|e| {
        not_writable_error(&root_display, &e).unwrap_or_else(|| CommandError::Other(e.into()))
    })?;

    let dest = dest_dir.join(&name);
    // A fast, clear Conflict for the common case; `place_file`'s
    // `create_new` below is the real race-safe guarantee (this check alone
    // is a TOCTOU under concurrent uploads of the same name).
    if dest.exists() {
        return Err(CommandError::Conflict(format!(
            "a file named {name} already exists in the root"
        )));
    }

    // Move the file in (atomically-exclusive create + copy), fsync it.
    if let Err(err) = place_file(source, &dest) {
        if let Some(io_err) = err.downcast_ref::<std::io::Error>() {
            if io_err.kind() == std::io::ErrorKind::AlreadyExists {
                return Err(CommandError::Conflict(format!(
                    "a file named {name} already exists in the root"
                )));
            }
            if let Some(not_writable) = not_writable_error(&root_display, io_err) {
                return Err(not_writable);
            }
        }
        return Err(CommandError::Other(err));
    }

    // Rescan live if asked AND a handle is present (HTTP); the CLI applies it on
    // restart. A batch upload passes `do_rescan = false` for every file and
    // issues a single rescan when it finishes, so an album scans once.
    let index_version = if do_rescan {
        match ctx.rescan {
            Some(rescan) => Some(rescan.rescan(roots).map_err(CommandError::Other)?.0),
            None => None,
        }
    } else {
        None
    };
    Ok(CommandOutput::Uploaded {
        path: dest,
        index_version,
    })
}

/// Map a filesystem write failure under a managed root to a clear, actionable
/// `BadRequest` when the root is simply not writable (a read-only mount or
/// restricted ownership), rather than letting it fall through to an opaque
/// `Other` -> `500 {"error":"server error"}`. In the normal admin-managed
/// deployment every root is writable; a read-only root is a deliberate
/// serve-only setup, in which case uploads genuinely cannot land and the user
/// needs to be told why (not handed a generic server error on every file).
fn not_writable_error(root_display: &str, e: &std::io::Error) -> Option<CommandError> {
    matches!(
        e.kind(),
        std::io::ErrorKind::ReadOnlyFilesystem | std::io::ErrorKind::PermissionDenied
    )
    .then(|| {
        CommandError::BadRequest(format!(
            "the library root {root_display} is not writable (read-only mount or \
             restricted permissions); mount it read-write to upload into it"
        ))
    })
}

/// Resolve `sub` as a subfolder under `root` for an upload: it must be a plain
/// relative descent (each component a safe filename, no `..`, no absolute or
/// prefix component), and the joined directory must stay inside `root`. An
/// empty `sub` resolves to `root` itself. This is the write-side guard that
/// lets a drop onto a folder node land there without any path escaping the
/// managed root.
fn resolve_subdir(root: &Path, sub: &Path) -> Result<std::path::PathBuf, CommandError> {
    use std::path::Component;
    if sub.as_os_str().is_empty() {
        return Ok(root.to_path_buf());
    }
    for component in sub.components() {
        match component {
            Component::Normal(c) => {
                let name = c
                    .to_str()
                    .ok_or_else(|| CommandError::BadRequest("invalid subpath".into()))?;
                if has_unsafe_filename_chars(name) {
                    return Err(CommandError::BadRequest("invalid subpath".into()));
                }
            }
            _ => {
                return Err(CommandError::BadRequest(
                    "subpath must be a plain relative path (no '..' or absolute)".into(),
                ));
            }
        }
    }
    let joined = root.join(sub);
    // With only `Normal` components this always holds; re-check after the join
    // so a future change can never silently escape the root.
    if !joined.starts_with(root) {
        return Err(CommandError::BadRequest("subpath escapes the root".into()));
    }
    Ok(joined)
}

/// `library-remove`: delete each file in `paths`, prune any directory they
/// empty, then rescan. Every path is validated to sit inside a managed root
/// BEFORE anything is deleted, so a request that names even one path outside the
/// library removes nothing (a clean `BadRequest`, never a partial delete). Only
/// regular files are removed; a missing file is treated as already-gone so a
/// re-issued delete (or a companion a sibling delete already took) is
/// idempotent. The resolved paths come from the adapter (an album/track id
/// mapped through the live index) or a CLI operator; they are never taken from
/// an HTTP JSON body (`#[serde(skip)]` on the command), so a `/command` caller
/// cannot ask the server to delete an arbitrary server-side path.
pub(super) fn remove(ctx: &Ctx, paths: &[PathBuf]) -> Result<CommandOutput, CommandError> {
    let Some(roots) = ctx.roots else {
        return Err(CommandError::BadRequest("roots store unavailable".into()));
    };
    if paths.is_empty() {
        return Err(CommandError::BadRequest("no files to remove".into()));
    }
    let managed = roots.list();

    // Validate EVERYTHING before deleting ANYTHING: one path outside every
    // managed root refuses the whole request with nothing removed.
    for path in paths {
        if !path_within_any_root(path, &managed) {
            return Err(CommandError::BadRequest(format!(
                "path is not inside a managed root: {}",
                path.display()
            )));
        }
    }

    let mut removed = 0usize;
    let mut dirs: Vec<PathBuf> = Vec::new();
    for path in paths {
        match std::fs::remove_file(path) {
            Ok(()) => {
                removed += 1;
                if let Some(parent) = path.parent() {
                    dirs.push(parent.to_path_buf());
                }
            }
            // Already gone: idempotent, not an error.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(CommandError::Other(e.into())),
        }
    }

    prune_empty_dirs(&dirs, &managed);

    // Rescan live if a handle is present (HTTP); the CLI applies it on restart.
    let index_version = match ctx.rescan {
        Some(rescan) => Some(rescan.rescan(roots).map_err(CommandError::Other)?.0),
        None => None,
    };
    Ok(CommandOutput::Removed {
        removed,
        index_version,
    })
}

/// Whether `path` resolves inside one of `roots`, using the same component-wise,
/// case-folded-on-Windows normalization the roots store and scanner use (via
/// [`crate::index::normalized_root`]), so a non-canonical but equivalent spelling
/// still matches. A prefix test anchored at a separator, so `/musiconly` never
/// counts as inside `/music`. This is the delete-side guard: a path that does
/// not sit strictly under a managed root is refused.
fn path_within_any_root(path: &Path, roots: &[PathBuf]) -> bool {
    let np = crate::index::normalized_root(path);
    roots.iter().any(|r| {
        let nr = crate::index::normalized_root(r);
        np.starts_with(&format!("{nr}/"))
    })
}

/// Remove any directory in `dirs` left empty by a delete, walking upward through
/// now-empty ancestors, stopping at (and never removing) a managed root or the
/// first non-empty directory. Deepest paths first, so a child is pruned before
/// its parent is considered. Best-effort: `remove_dir` only succeeds on an empty
/// directory, which is exactly the gate, so a dir that still holds files just
/// ends that chain. Nothing here can fail the delete, which already happened.
fn prune_empty_dirs(dirs: &[PathBuf], roots: &[PathBuf]) {
    let is_root = |p: &Path| {
        let np = crate::index::normalized_root(p);
        roots.iter().any(|r| crate::index::normalized_root(r) == np)
    };
    let mut queue: Vec<PathBuf> = dirs.to_vec();
    queue.sort();
    queue.dedup();
    queue.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    for dir in queue {
        let mut cur = dir;
        while !is_root(&cur) {
            if std::fs::remove_dir(&cur).is_err() {
                break;
            }
            match cur.parent() {
                Some(parent) => cur = parent.to_path_buf(),
                None => break,
            }
        }
    }
}

/// `status`: the server crate version, user/root counts, and (when `ctx`
/// carries a live [`crate::metrics::Metrics`] handle, i.e. over HTTP, not the
/// CLI) the current uptime and `/v0` request/byte counters.
pub(super) fn status(ctx: &Ctx) -> Result<CommandOutput, CommandError> {
    Ok(CommandOutput::Status {
        version: crate::version().to_string(),
        user_count: ctx.users.list().len(),
        root_count: ctx.roots.map(|r| r.list().len()),
        metrics: ctx.metrics.map(|m| m.snapshot()),
    })
}

/// Place `source` at `dest`: create `dest` atomically-exclusive (`create_new`,
/// which fails with `AlreadyExists` rather than silently overwriting, unlike
/// a plain `rename`/`copy` on both Unix and Windows), copy the source bytes
/// into it, fsync, then remove the source. `create_new` is what actually
/// closes the race `upload`'s `dest.exists()` pre-check cannot: of two
/// concurrent uploads of the same name, at most one `open` call here
/// succeeds, the other observes `AlreadyExists` and the caller reports a
/// clean `Conflict`, never a clobbered file. This drops the same-filesystem
/// `rename` fast path the old implementation had, acceptable here since the
/// bytes were just spooled to a temp file anyway.
///
/// If the copy (or the source open, or the fsync) fails AFTER `create_new`
/// has already claimed `dest`, the empty/partial `dest` is removed before the
/// error propagates. Without this, a failed copy would leave a landmine: the
/// claimed name then bricks every future upload of that filename, since
/// `create_new` would keep observing a pre-existing file and reporting a
/// `Conflict` even though nothing was ever really placed there. `create_new`
/// itself failing with `AlreadyExists` is a different case (a genuinely
/// pre-existing file we did not create) and must NOT be removed; the `?`
/// above returns before any cleanup logic runs, so that path is untouched.
fn place_file(source: &Path, dest: &Path) -> anyhow::Result<()> {
    let dest_file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)?;
    if let Err(err) = copy_into(source, dest_file) {
        let _ = std::fs::remove_file(dest);
        return Err(err);
    }
    if let Err(err) = std::fs::remove_file(source) {
        tracing::warn!(
            error = %err,
            source = %source.display(),
            "failed to remove the spooled upload source after placing it",
        );
    }
    Ok(())
}

/// Copy `source`'s bytes into the already-opened `dest_file` and fsync it.
/// Split out of [`place_file`] so a failure here (as opposed to
/// `create_new`'s own `AlreadyExists`) is the one case that must clean up the
/// just-created `dest`.
fn copy_into(source: &Path, mut dest_file: std::fs::File) -> anyhow::Result<()> {
    let mut src_file = std::fs::File::open(source)?;
    std::io::copy(&mut src_file, &mut dest_file)?;
    dest_file.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Mutex;

    use super::*;
    use crate::capability::Capability;
    use crate::command::{Actor, Rescan};
    use crate::domain::IndexVersion;
    use crate::domain::UserId;
    use crate::domain::ports::{UserStore, UserView};
    use crate::roots::RootsPort;

    /// A `UserStore` the rescan tests never touch; panics if called.
    struct NoUsers;
    impl UserStore for NoUsers {
        fn verify(&self, _u: &str, _p: &str) -> Option<UserId> {
            unreachable!("rescan does not touch the user store")
        }
        fn add_user(&self, _u: &str, _p: &str, _c: &[Capability]) -> anyhow::Result<UserId> {
            unreachable!("rescan does not touch the user store")
        }
        fn list(&self) -> Vec<UserView> {
            unreachable!("rescan does not touch the user store")
        }
        fn remove(&self, _id: UserId) -> anyhow::Result<bool> {
            unreachable!("rescan does not touch the user store")
        }
        fn set_caps(&self, _id: UserId, _c: &[Capability]) -> anyhow::Result<bool> {
            unreachable!("rescan does not touch the user store")
        }
        fn set_password(&self, _id: UserId, _p: &str) -> anyhow::Result<bool> {
            unreachable!("rescan does not touch the user store")
        }
    }

    /// A `UserStore` that reports a fixed user list, for the `status` tests.
    struct FakeUsers(Vec<UserView>);
    impl UserStore for FakeUsers {
        fn verify(&self, _u: &str, _p: &str) -> Option<UserId> {
            unreachable!("status does not verify credentials")
        }
        fn add_user(&self, _u: &str, _p: &str, _c: &[Capability]) -> anyhow::Result<UserId> {
            unreachable!("status does not add users")
        }
        fn list(&self) -> Vec<UserView> {
            self.0.clone()
        }
        fn remove(&self, _id: UserId) -> anyhow::Result<bool> {
            unreachable!("status does not remove users")
        }
        fn set_caps(&self, _id: UserId, _c: &[Capability]) -> anyhow::Result<bool> {
            unreachable!("status does not set caps")
        }
        fn set_password(&self, _id: UserId, _p: &str) -> anyhow::Result<bool> {
            unreachable!("status does not set passwords")
        }
    }

    /// A fake [`Rescan`] that always succeeds with a fixed version.
    struct FakeRescan(u64);
    impl Rescan for FakeRescan {
        fn rescan(&self, _roots: &dyn RootsPort) -> anyhow::Result<IndexVersion> {
            Ok(IndexVersion(self.0))
        }
    }

    /// A fake [`RootsPort`] that always reports a fixed roots list.
    struct FakeRoots(Vec<PathBuf>);
    impl RootsPort for FakeRoots {
        fn list(&self) -> Vec<PathBuf> {
            self.0.clone()
        }
        fn add(&self, _root: PathBuf) -> anyhow::Result<bool> {
            unreachable!("rescan does not add roots")
        }
        fn remove(&self, _root: &std::path::Path) -> anyhow::Result<bool> {
            unreachable!("rescan does not remove roots")
        }
    }

    /// A fake [`RootsPort`] backed by a `Mutex<Vec<PathBuf>>` (the trait
    /// requires `Send + Sync`, so a `RefCell` will not do), so the
    /// roots-add/roots-remove tests can exercise real mutation (unlike
    /// [`FakeRoots`], which only backs the read-only rescan tests).
    struct MutFakeRoots(Mutex<Vec<PathBuf>>);
    impl RootsPort for MutFakeRoots {
        fn list(&self) -> Vec<PathBuf> {
            self.0.lock().unwrap().clone()
        }
        fn add(&self, root: PathBuf) -> anyhow::Result<bool> {
            let mut roots = self.0.lock().unwrap();
            if roots.contains(&root) {
                return Ok(false);
            }
            roots.push(root);
            Ok(true)
        }
        fn remove(&self, root: &std::path::Path) -> anyhow::Result<bool> {
            let mut roots = self.0.lock().unwrap();
            let before = roots.len();
            roots.retain(|r| r != root);
            Ok(roots.len() != before)
        }
    }

    #[test]
    fn rescan_without_a_roots_store_is_a_bad_request() {
        let users = NoUsers;
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: None,
            roots: None,
            metrics: None,
        };
        let err = rescan(&ctx).unwrap_err();
        assert!(matches!(err, CommandError::BadRequest(_)));
    }

    #[test]
    fn rescan_without_a_handle_is_a_bad_request() {
        let users = NoUsers;
        let fake_roots = FakeRoots(vec![PathBuf::from("/music")]);
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: None,
            roots: Some(&fake_roots),
            metrics: None,
        };
        let err = rescan(&ctx).unwrap_err();
        assert!(matches!(err, CommandError::BadRequest(_)));
    }

    #[test]
    fn rescan_with_a_handle_reports_the_new_version() {
        let users = NoUsers;
        let handle = FakeRescan(7);
        let fake_roots = FakeRoots(vec![PathBuf::from("/music")]);
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: Some(&handle),
            roots: Some(&fake_roots),
            metrics: None,
        };
        let out = rescan(&ctx).unwrap();
        match out {
            CommandOutput::Rescanned { index_version } => assert_eq!(index_version, 7),
            other => panic!("expected Rescanned, got {other:?}"),
        }
    }

    #[test]
    fn roots_list_without_a_roots_store_is_a_bad_request() {
        let users = NoUsers;
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: None,
            roots: None,
            metrics: None,
        };
        let err = roots_list(&ctx).unwrap_err();
        assert!(matches!(err, CommandError::BadRequest(_)));
    }

    #[test]
    fn roots_list_reports_the_store() {
        let users = NoUsers;
        let fake_roots = FakeRoots(vec![PathBuf::from("/music")]);
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: None,
            roots: Some(&fake_roots),
            metrics: None,
        };
        let out = roots_list(&ctx).unwrap();
        match out {
            CommandOutput::Roots { roots } => assert_eq!(roots, vec![PathBuf::from("/music")]),
            other => panic!("expected Roots, got {other:?}"),
        }
    }

    #[test]
    fn roots_add_without_a_roots_store_is_a_bad_request() {
        let users = NoUsers;
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: None,
            roots: None,
            metrics: None,
        };
        let err = roots_add(&ctx, PathBuf::from("/music")).unwrap_err();
        assert!(matches!(err, CommandError::BadRequest(_)));
    }

    #[test]
    fn roots_add_duplicate_is_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let users = NoUsers;
        let fake_roots = MutFakeRoots(Mutex::new(vec![root.clone()]));
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: None,
            roots: Some(&fake_roots),
            metrics: None,
        };
        let err = roots_add(&ctx, root).unwrap_err();
        assert!(matches!(err, CommandError::Conflict(_)));
    }

    #[test]
    fn roots_add_without_a_rescan_handle_still_persists_and_reports_the_list() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let users = NoUsers;
        let fake_roots = MutFakeRoots(Mutex::new(vec![]));
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: None,
            roots: Some(&fake_roots),
            metrics: None,
        };
        let out = roots_add(&ctx, root.clone()).unwrap();
        match out {
            CommandOutput::Roots { roots } => assert_eq!(roots, vec![root.clone()]),
            other => panic!("expected Roots, got {other:?}"),
        }
        // Persisted even with no live rescan handle (the CLI/offline case).
        assert_eq!(fake_roots.list(), vec![root]);
    }

    #[test]
    fn roots_add_with_a_handle_triggers_a_live_rescan() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let users = NoUsers;
        let handle = FakeRescan(9);
        let fake_roots = MutFakeRoots(Mutex::new(vec![]));
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: Some(&handle),
            roots: Some(&fake_roots),
            metrics: None,
        };
        let out = roots_add(&ctx, root.clone()).unwrap();
        match out {
            CommandOutput::Roots { roots } => assert_eq!(roots, vec![root]),
            other => panic!("expected Roots, got {other:?}"),
        }
    }

    #[test]
    fn roots_add_nonexistent_path_is_a_bad_request_and_does_not_persist() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("does-not-exist");
        let users = NoUsers;
        let fake_roots = MutFakeRoots(Mutex::new(vec![]));
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: None,
            roots: Some(&fake_roots),
            metrics: None,
        };
        let err = roots_add(&ctx, missing).unwrap_err();
        assert!(matches!(err, CommandError::BadRequest(_)));
        assert_eq!(
            fake_roots.list(),
            Vec::<PathBuf>::new(),
            "a bad path must never reach the store"
        );
    }

    #[test]
    fn roots_remove_without_a_roots_store_is_a_bad_request() {
        let users = NoUsers;
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: None,
            roots: None,
            metrics: None,
        };
        let err = roots_remove(&ctx, PathBuf::from("/music")).unwrap_err();
        assert!(matches!(err, CommandError::BadRequest(_)));
    }

    #[test]
    fn roots_remove_unknown_is_not_found() {
        let users = NoUsers;
        let fake_roots = MutFakeRoots(Mutex::new(vec![PathBuf::from("/music")]));
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: None,
            roots: Some(&fake_roots),
            metrics: None,
        };
        let err = roots_remove(&ctx, PathBuf::from("/other")).unwrap_err();
        assert!(matches!(err, CommandError::NotFound));
    }

    #[test]
    fn roots_remove_persists_and_reports_the_updated_list() {
        let users = NoUsers;
        let fake_roots = MutFakeRoots(Mutex::new(vec![
            PathBuf::from("/music"),
            PathBuf::from("/more-music"),
        ]));
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: None,
            roots: Some(&fake_roots),
            metrics: None,
        };
        let out = roots_remove(&ctx, PathBuf::from("/music")).unwrap();
        match out {
            CommandOutput::Roots { roots } => {
                assert_eq!(roots, vec![PathBuf::from("/more-music")]);
            }
            other => panic!("expected Roots, got {other:?}"),
        }
    }

    #[test]
    fn has_unsafe_filename_chars_flags_colons_and_control_chars() {
        assert!(has_unsafe_filename_chars("evil:stream.flac"));
        assert!(has_unsafe_filename_chars("bad\u{0}name.flac"));
        assert!(!has_unsafe_filename_chars("normal-name.flac"));
    }

    #[test]
    fn upload_without_a_roots_store_is_a_bad_request() {
        let users = NoUsers;
        let src_dir = tempfile::tempdir().unwrap();
        let source = src_dir.path().join("song.flac");
        std::fs::write(&source, b"fake flac bytes").unwrap();
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: None,
            roots: None,
            metrics: None,
        };
        let err = upload(&ctx, &source, None, None, true).unwrap_err();
        assert!(matches!(err, CommandError::BadRequest(_)));
    }

    #[test]
    fn upload_places_the_file_in_the_root_and_rescans_live() {
        let users = NoUsers;
        let root_dir = tempfile::tempdir().unwrap();
        let root = root_dir.path().to_path_buf();
        let src_dir = tempfile::tempdir().unwrap();
        let source = src_dir.path().join("song.flac");
        std::fs::write(&source, b"fake flac bytes").unwrap();
        let fake_roots = FakeRoots(vec![root.clone()]);
        let handle = FakeRescan(5);
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: Some(&handle),
            roots: Some(&fake_roots),
            metrics: None,
        };
        let out = upload(&ctx, &source, None, None, true).unwrap();
        match out {
            CommandOutput::Uploaded {
                path,
                index_version,
            } => {
                assert_eq!(path, root.join("song.flac"));
                assert!(path.is_file(), "the file must land in the root");
                assert_eq!(index_version, Some(5));
            }
            other => panic!("expected Uploaded, got {other:?}"),
        }
    }

    #[test]
    fn a_read_only_root_maps_to_a_clear_bad_request_not_a_server_error() {
        // A read-only mount or a root owned by another user surfaces as EROFS /
        // EACCES from the filesystem; those must become an actionable
        // BadRequest (400) that names the root, NOT an opaque Other (500
        // "server error"), which is what every upload returned when the deploy
        // mounted /music read-only.
        let root = "/music";
        for kind in [
            std::io::ErrorKind::ReadOnlyFilesystem,
            std::io::ErrorKind::PermissionDenied,
        ] {
            let err = std::io::Error::from(kind);
            match not_writable_error(root, &err) {
                Some(CommandError::BadRequest(m)) => {
                    assert!(m.contains(root), "message names the root: {m}");
                    assert!(m.contains("not writable"), "message is actionable: {m}");
                    assert!(m.contains("read-write"), "message says how to fix it: {m}");
                }
                other => panic!("expected a BadRequest for {kind:?}, got {other:?}"),
            }
        }
        // An unrelated IO error is left alone (falls through to Other/500).
        let unrelated = std::io::Error::from(std::io::ErrorKind::NotFound);
        assert!(
            not_writable_error(root, &unrelated).is_none(),
            "only not-writable kinds should be remapped"
        );
    }

    #[test]
    fn upload_rejects_a_non_audio_extension() {
        let users = NoUsers;
        let root_dir = tempfile::tempdir().unwrap();
        let root = root_dir.path().to_path_buf();
        let src_dir = tempfile::tempdir().unwrap();
        let source = src_dir.path().join("notes.txt");
        std::fs::write(&source, b"not audio").unwrap();
        let fake_roots = FakeRoots(vec![root]);
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: None,
            roots: Some(&fake_roots),
            metrics: None,
        };
        let err = upload(&ctx, &source, None, None, true).unwrap_err();
        assert!(matches!(err, CommandError::BadRequest(_)));
    }

    #[test]
    fn upload_rejects_a_root_that_is_not_managed() {
        let users = NoUsers;
        let managed_dir = tempfile::tempdir().unwrap();
        let managed = managed_dir.path().to_path_buf();
        let other_dir = tempfile::tempdir().unwrap();
        let other = other_dir.path().to_path_buf();
        let src_dir = tempfile::tempdir().unwrap();
        let source = src_dir.path().join("song.flac");
        std::fs::write(&source, b"fake flac bytes").unwrap();
        let fake_roots = FakeRoots(vec![managed]);
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: None,
            roots: Some(&fake_roots),
            metrics: None,
        };
        let err = upload(&ctx, &source, Some(other.as_path()), None, true).unwrap_err();
        assert!(matches!(err, CommandError::BadRequest(_)));
    }

    #[test]
    fn upload_rejects_a_destination_that_already_exists() {
        let users = NoUsers;
        let root_dir = tempfile::tempdir().unwrap();
        let root = root_dir.path().to_path_buf();
        std::fs::write(root.join("song.flac"), b"already here").unwrap();
        let src_dir = tempfile::tempdir().unwrap();
        let source = src_dir.path().join("song.flac");
        std::fs::write(&source, b"fake flac bytes").unwrap();
        let fake_roots = FakeRoots(vec![root]);
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: None,
            roots: Some(&fake_roots),
            metrics: None,
        };
        let err = upload(&ctx, &source, None, None, true).unwrap_err();
        assert!(matches!(err, CommandError::Conflict(_)));
    }

    #[test]
    fn upload_rejects_a_missing_source_file() {
        let users = NoUsers;
        let root_dir = tempfile::tempdir().unwrap();
        let root = root_dir.path().to_path_buf();
        let src_dir = tempfile::tempdir().unwrap();
        let source = src_dir.path().join("missing.flac");
        let fake_roots = FakeRoots(vec![root]);
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: None,
            roots: Some(&fake_roots),
            metrics: None,
        };
        let err = upload(&ctx, &source, None, None, true).unwrap_err();
        assert!(matches!(err, CommandError::BadRequest(_)));
    }

    #[test]
    fn upload_without_a_rescan_handle_still_places_the_file() {
        let users = NoUsers;
        let root_dir = tempfile::tempdir().unwrap();
        let root = root_dir.path().to_path_buf();
        let src_dir = tempfile::tempdir().unwrap();
        let source = src_dir.path().join("song.flac");
        std::fs::write(&source, b"fake flac bytes").unwrap();
        let fake_roots = FakeRoots(vec![root.clone()]);
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: None,
            roots: Some(&fake_roots),
            metrics: None,
        };
        let out = upload(&ctx, &source, None, None, true).unwrap();
        match out {
            CommandOutput::Uploaded {
                path,
                index_version,
            } => {
                assert_eq!(path, root.join("song.flac"));
                assert!(
                    path.is_file(),
                    "the file must still be placed without a live rescan"
                );
                assert_eq!(index_version, None);
            }
            other => panic!("expected Uploaded, got {other:?}"),
        }
    }

    #[test]
    fn place_file_removes_dest_on_a_mid_copy_failure() {
        let dest_dir = tempfile::tempdir().unwrap();
        let dest = dest_dir.path().join("song.flac");
        // A source that does not exist: `create_new` on `dest` succeeds
        // (claiming the name), then `copy_into`'s `File::open(source)` fails.
        // This is the exact failure shape the fix targets: ANY failure after
        // `create_new` succeeds must not leave a landmine `dest` behind, or
        // every future upload of this filename would hit a false Conflict.
        let missing_source = dest_dir.path().join("does-not-exist.flac");
        let err = place_file(&missing_source, &dest).unwrap_err();
        assert!(
            err.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound),
            "expected a NotFound io error opening the missing source, got {err:?}"
        );
        assert!(
            !dest.exists(),
            "a mid-copy failure must not leave an empty/partial dest behind"
        );
    }

    #[test]
    fn place_file_leaves_a_genuinely_pre_existing_dest_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("song.flac");
        std::fs::write(&dest, b"already here, not ours").unwrap();
        let src_dir = tempfile::tempdir().unwrap();
        let source = src_dir.path().join("song.flac");
        std::fs::write(&source, b"incoming bytes").unwrap();

        // `create_new` itself fails with AlreadyExists here (a file we did not
        // create); that must NOT trigger the cleanup path, unlike the test
        // above.
        let err = place_file(&source, &dest).unwrap_err();
        assert!(
            err.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::AlreadyExists),
            "expected AlreadyExists from create_new, got {err:?}"
        );
        assert_eq!(
            std::fs::read(&dest).unwrap(),
            b"already here, not ours",
            "a pre-existing dest we did not create must be left untouched"
        );
    }

    #[test]
    fn status_without_metrics_reports_version_and_counts() {
        let users = FakeUsers(vec![
            UserView {
                id: 1,
                name: "a".into(),
                caps: vec![Capability::All],
            },
            UserView {
                id: 2,
                name: "b".into(),
                caps: vec![Capability::Stream],
            },
        ]);
        let fake_roots = FakeRoots(vec![PathBuf::from("/music")]);
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: None,
            roots: Some(&fake_roots),
            metrics: None,
        };
        let out = status(&ctx).unwrap();
        match out {
            CommandOutput::Status {
                version,
                user_count,
                root_count,
                metrics,
            } => {
                assert_eq!(version, crate::version());
                assert_eq!(user_count, 2);
                assert_eq!(root_count, Some(1));
                assert!(metrics.is_none(), "the CLI has no live metrics handle");
            }
            other => panic!("expected Status, got {other:?}"),
        }
    }

    #[test]
    fn status_with_a_metrics_handle_reports_a_snapshot() {
        let users = FakeUsers(vec![UserView {
            id: 1,
            name: "a".into(),
            caps: vec![Capability::All],
        }]);
        let metrics = crate::metrics::Metrics::new();
        metrics.record_request();
        metrics.record_bytes(42);
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: None,
            roots: None,
            metrics: Some(&metrics),
        };
        let out = status(&ctx).unwrap();
        match out {
            CommandOutput::Status {
                root_count,
                metrics: snapshot,
                ..
            } => {
                assert_eq!(root_count, None, "no roots store in this context");
                let snapshot = snapshot.expect("a metrics handle was provided");
                assert_eq!(snapshot.v0_requests, 1);
                assert_eq!(snapshot.bytes_served, 42);
            }
            other => panic!("expected Status, got {other:?}"),
        }
    }

    #[test]
    fn resolve_subdir_accepts_a_plain_relative_descent() {
        let root = PathBuf::from("/music");
        let got = resolve_subdir(&root, Path::new("Artist/Album")).unwrap();
        assert!(got.starts_with(&root));
        assert!(got.ends_with("Album"));
    }

    #[test]
    fn resolve_subdir_empty_is_the_root() {
        let root = PathBuf::from("/music");
        assert_eq!(resolve_subdir(&root, Path::new("")).unwrap(), root);
    }

    #[test]
    fn resolve_subdir_rejects_dotdot() {
        let root = PathBuf::from("/music");
        assert!(matches!(
            resolve_subdir(&root, Path::new("../etc")),
            Err(CommandError::BadRequest(_))
        ));
        assert!(matches!(
            resolve_subdir(&root, Path::new("a/../../b")),
            Err(CommandError::BadRequest(_))
        ));
    }

    #[test]
    fn resolve_subdir_rejects_absolute_and_prefix_components() {
        let root = PathBuf::from("/music");
        assert!(matches!(
            resolve_subdir(&root, Path::new("/etc/passwd")),
            Err(CommandError::BadRequest(_))
        ));
    }

    #[test]
    fn is_uploadable_ext_accepts_audio_and_companions_only() {
        assert!(is_uploadable_ext(Path::new("song.flac")));
        assert!(is_uploadable_ext(Path::new("song.MP3")));
        assert!(is_uploadable_ext(Path::new("cover.jpg")));
        assert!(is_uploadable_ext(Path::new("folder.PNG")));
        assert!(is_uploadable_ext(Path::new("lyrics.lrc")));
        assert!(is_uploadable_ext(Path::new("album.cue")));
        // Scans and booklets as real rips store them.
        assert!(is_uploadable_ext(Path::new("booklet.jxl")));
        assert!(is_uploadable_ext(Path::new("back.TIFF")));
        assert!(is_uploadable_ext(Path::new("liner.pdf")));
        assert!(!is_uploadable_ext(Path::new("notes.txt")));
        assert!(!is_uploadable_ext(Path::new("rip.log")));
        assert!(!is_uploadable_ext(Path::new("run.sh")));
        // The folder-browser flag stays audio-only even though uploads accept more.
        assert!(is_audio_ext(Path::new("song.flac")));
        assert!(!is_audio_ext(Path::new("cover.jpg")));
    }

    #[test]
    fn upload_accepts_a_companion_cover_image() {
        let users = NoUsers;
        let root_dir = tempfile::tempdir().unwrap();
        let root = root_dir.path().to_path_buf();
        let src_dir = tempfile::tempdir().unwrap();
        let source = src_dir.path().join("cover.jpg");
        std::fs::write(&source, b"img bytes").unwrap();
        let fake_roots = FakeRoots(vec![root.clone()]);
        let handle = FakeRescan(5);
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: Some(&handle),
            roots: Some(&fake_roots),
            metrics: None,
        };
        let out = upload(&ctx, &source, None, None, true).unwrap();
        match out {
            CommandOutput::Uploaded { path, .. } => {
                assert_eq!(path, root.join("cover.jpg"));
                assert!(path.is_file(), "a companion file is placed like audio");
            }
            other => panic!("expected Uploaded, got {other:?}"),
        }
    }

    #[test]
    fn upload_with_rescan_false_places_the_file_but_does_not_rescan() {
        let users = NoUsers;
        let root_dir = tempfile::tempdir().unwrap();
        let root = root_dir.path().to_path_buf();
        let src_dir = tempfile::tempdir().unwrap();
        let source = src_dir.path().join("song.flac");
        std::fs::write(&source, b"fake flac bytes").unwrap();
        let fake_roots = FakeRoots(vec![root]);
        let handle = FakeRescan(9);
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: Some(&handle),
            roots: Some(&fake_roots),
            metrics: None,
        };
        // A batch member: the file lands, but no rescan runs despite the handle,
        // so the caller issues ONE rescan once the whole batch has uploaded.
        let out = upload(&ctx, &source, None, None, false).unwrap();
        match out {
            CommandOutput::Uploaded {
                path,
                index_version,
            } => {
                assert!(path.is_file(), "the file is still placed");
                assert_eq!(index_version, None, "the rescan was deferred");
            }
            other => panic!("expected Uploaded, got {other:?}"),
        }
    }

    #[test]
    fn remove_deletes_files_and_prunes_emptied_dirs_up_to_the_root() {
        let root_dir = tempfile::tempdir().unwrap();
        let root = root_dir.path().to_path_buf();
        let album = root.join("Artist").join("Album");
        std::fs::create_dir_all(&album).unwrap();
        let track = album.join("01.flac");
        std::fs::write(&track, b"bytes").unwrap();
        let users = NoUsers;
        let handle = FakeRescan(11);
        let fake_roots = FakeRoots(vec![root.clone()]);
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: Some(&handle),
            roots: Some(&fake_roots),
            metrics: None,
        };
        let out = remove(&ctx, std::slice::from_ref(&track)).unwrap();
        match out {
            CommandOutput::Removed {
                removed,
                index_version,
            } => {
                assert_eq!(removed, 1);
                assert_eq!(index_version, Some(11));
            }
            other => panic!("expected Removed, got {other:?}"),
        }
        assert!(!track.exists(), "the file is gone");
        assert!(!album.exists(), "the emptied album dir is pruned");
        assert!(
            !root.join("Artist").exists(),
            "the emptied artist dir is pruned too"
        );
        assert!(root.exists(), "the managed root itself is never pruned");
    }

    #[test]
    fn remove_refuses_a_path_outside_every_root_and_deletes_nothing() {
        let root_dir = tempfile::tempdir().unwrap();
        let root = root_dir.path().to_path_buf();
        let outside_dir = tempfile::tempdir().unwrap();
        let outside = outside_dir.path().join("secret.flac");
        std::fs::write(&outside, b"bytes").unwrap();
        let users = NoUsers;
        let fake_roots = FakeRoots(vec![root]);
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: None,
            roots: Some(&fake_roots),
            metrics: None,
        };
        let err = remove(&ctx, std::slice::from_ref(&outside)).unwrap_err();
        assert!(matches!(err, CommandError::BadRequest(_)));
        assert!(
            outside.exists(),
            "a path outside every managed root must never be deleted"
        );
    }

    #[test]
    fn remove_is_idempotent_for_an_already_missing_file() {
        let root_dir = tempfile::tempdir().unwrap();
        let root = root_dir.path().to_path_buf();
        let missing = root.join("gone.flac");
        let users = NoUsers;
        let fake_roots = FakeRoots(vec![root]);
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: None,
            roots: Some(&fake_roots),
            metrics: None,
        };
        let out = remove(&ctx, std::slice::from_ref(&missing)).unwrap();
        match out {
            CommandOutput::Removed { removed, .. } => {
                assert_eq!(removed, 0, "a missing file is a no-op, not an error");
            }
            other => panic!("expected Removed, got {other:?}"),
        }
    }

    #[test]
    fn remove_leaves_a_dir_that_still_holds_a_companion_file() {
        let root_dir = tempfile::tempdir().unwrap();
        let root = root_dir.path().to_path_buf();
        let album = root.join("Album");
        std::fs::create_dir_all(&album).unwrap();
        let track = album.join("01.flac");
        std::fs::write(&track, b"bytes").unwrap();
        let cover = album.join("cover.jpg");
        std::fs::write(&cover, b"img").unwrap();
        let users = NoUsers;
        let fake_roots = FakeRoots(vec![root]);
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: None,
            roots: Some(&fake_roots),
            metrics: None,
        };
        remove(&ctx, std::slice::from_ref(&track)).unwrap();
        assert!(!track.exists());
        assert!(
            album.exists(),
            "a dir with a leftover companion must not be pruned"
        );
        assert!(cover.exists(), "the untargeted companion is left untouched");
    }
}
