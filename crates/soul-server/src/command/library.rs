//! Per-command logic for the library (non-user) admin commands. Mirrors
//! [`super::users`]: each function takes the shared [`Ctx`](super::Ctx) and
//! returns a [`CommandOutput`](super::CommandOutput) or a
//! [`CommandError`](super::CommandError); [`AdminCommand::run`](super::AdminCommand::run)
//! is the only caller.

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
    let version = rescan.rescan(&roots.list()).map_err(CommandError::Other)?;
    Ok(CommandOutput::Rescanned {
        index_version: version.0,
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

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
        fn rescan(&self, _roots: &[PathBuf]) -> anyhow::Result<IndexVersion> {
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
}
