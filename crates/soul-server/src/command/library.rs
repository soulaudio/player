//! Per-command logic for the library (non-user) admin commands. Mirrors
//! [`super::users`]: each function takes the shared [`Ctx`](super::Ctx) and
//! returns a [`CommandOutput`](super::CommandOutput) or a
//! [`CommandError`](super::CommandError); [`AdminCommand::run`](super::AdminCommand::run)
//! is the only caller.

use std::path::PathBuf;

use crate::command::{CommandError, CommandOutput, Ctx};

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
        };
        let out = roots_remove(&ctx, PathBuf::from("/music")).unwrap();
        match out {
            CommandOutput::Roots { roots } => {
                assert_eq!(roots, vec![PathBuf::from("/more-music")]);
            }
            other => panic!("expected Roots, got {other:?}"),
        }
    }
}
