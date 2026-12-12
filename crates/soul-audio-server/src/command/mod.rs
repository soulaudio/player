//! The command layer: one [`AdminCommand`] enum that the CLI (clap) parses
//! from argv and the HTTP admin API (serde, Phase B) parses from a JSON body,
//! plus the capability gate and the dispatch into the ports. Execution lives
//! here so both front doors share exactly one code path; the adapters only
//! translate I/O and supply the caller's capabilities.

mod library;
mod users;

use clap::Subcommand;
use serde::Deserialize;

/// The upload size cap, re-exported so the HTTP adapter (`proto::native`) can
/// enforce the same limit while streaming a multipart body to a temp file,
/// before the `Upload` command re-checks it against the spooled file's size.
pub use library::MAX_UPLOAD_BYTES;

/// The audio-extension allowlist check, re-exported so the folder browser
/// (`query::list_folder`) can flag which entries are playable tracks.
pub(crate) use library::is_audio_ext;

/// The upload allowlist check (audio plus companion art/lyrics/cue), re-exported
/// so the HTTP adapter (`proto::native`) can reject an unsupported upload before
/// spooling its body to disk, reusing the same allowlist the `Upload` command
/// re-checks later (defense in depth).
pub(crate) use library::is_uploadable_ext;

/// The unsafe-filename-character check (an NTFS alternate-data-stream colon
/// or a control character), re-exported so the HTTP adapter (`proto::native`)
/// can reject a client-supplied filename before ever spooling a temp file
/// under it, reusing the same check the `Upload` command re-runs once the
/// name is finalized for placement (defense in depth, and the only check the
/// CLI path gets).
pub(crate) use library::has_unsafe_filename_chars;

use crate::capability::Capability;
use crate::domain::UserId;
use crate::domain::ports::{UserStore, UserView};

/// A handle that can rebuild and hot-swap the served catalog. Present for the
/// HTTP adapter (which owns the live index); `None` for the CLI operator (a
/// rescan needs the running server's in-memory index).
pub trait Rescan: Send + Sync {
    /// Rebuild from the current contents of `roots` and swap in, returning the
    /// new version. Takes the roots SOURCE rather than a pre-captured list, so
    /// an implementation can read it under its own serialization lock: two
    /// concurrent roots mutations can then never race a stale, smaller list
    /// into the swap.
    fn rescan(
        &self,
        roots: &dyn crate::roots::RootsPort,
    ) -> anyhow::Result<crate::domain::IndexVersion>;
}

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
/// the index and metrics.
pub struct Ctx<'a> {
    /// The user/credential store.
    pub users: &'a dyn UserStore,
    /// The caller's authority (used by the user-mutation guards).
    pub actor: Actor,
    /// A handle to rebuild/hot-swap the catalog; `None` when offline (CLI).
    pub rescan: Option<&'a dyn Rescan>,
    /// The managed roots store; `None` only in contexts that never touch roots.
    pub roots: Option<&'a dyn crate::roots::RootsPort>,
    /// A metrics handle; `None` offline (CLI).
    pub metrics: Option<&'a crate::metrics::Metrics>,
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
        #[arg(skip)]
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
        #[arg(skip)]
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
    /// Rebuild the library index from its configured roots (runtime only).
    Rescan,
    /// List the managed library roots.
    RootsList,
    /// Add a library root (rescans on a running server).
    RootsAdd {
        /// The root directory to add.
        path: std::path::PathBuf,
    },
    /// Remove a library root (rescans on a running server).
    RootsRemove {
        /// The root directory to remove.
        path: std::path::PathBuf,
    },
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
        /// An optional relative subfolder under the target root to place the
        /// file in (created if missing). Must be relative with no `..`; a drop
        /// onto a folder node in the admin browser sets this.
        #[arg(long = "subpath")]
        #[serde(default)]
        subpath: Option<std::path::PathBuf>,
        /// Whether to rescan the live index after placing the file. Defaults to
        /// true, so a lone upload indexes immediately. The admin UI sets it
        /// false for every file in a batch and issues ONE rescan when the batch
        /// drains, so dropping a whole album scans once, not once per track.
        #[arg(long = "no-rescan", action = clap::ArgAction::SetFalse, default_value_t = true)]
        #[serde(default = "default_true")]
        rescan: bool,
    },
    /// Delete one or more files from the managed library, then rescan. The
    /// paths are set by the adapter (resolved from an album or track id via the
    /// live index) or a CLI operator; they are never taken from an HTTP JSON
    /// body (`#[serde(skip)]`), so a `/command` caller cannot ask the server to
    /// delete an arbitrary server-side path. Each path must resolve inside a
    /// managed root; emptied directories are pruned.
    LibraryRemove {
        /// The files to delete (CLI positional paths, or adapter-resolved).
        #[serde(skip)]
        paths: Vec<std::path::PathBuf>,
    },
    /// Report server version, user/root counts, and (when served over HTTP)
    /// live uptime and `/v0` metrics.
    Status,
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
    Users {
        /// The users.
        users: Vec<UserView>,
    },
    /// A mutation that succeeded with no payload (remove / passwd / set-caps).
    Done,
    /// The library index was rebuilt and hot-swapped.
    Rescanned {
        /// The index version served after the swap.
        index_version: u64,
    },
    /// The managed roots, after a list / add / remove.
    Roots {
        /// The current authoritative roots, in order.
        roots: Vec<std::path::PathBuf>,
    },
    /// Successful upload: where the file landed and the new index version (when a
    /// live rescan ran).
    Uploaded {
        /// The path the file was stored at.
        path: std::path::PathBuf,
        /// The new index version if a live rescan ran, else `None` (CLI: applies on restart).
        index_version: Option<u64>,
    },
    /// Files were removed from the library and (when live) the index rebuilt.
    Removed {
        /// How many files were actually deleted (a missing file counts as 0).
        removed: usize,
        /// The new index version if a live rescan ran, else `None` (CLI: applies on restart).
        index_version: Option<u64>,
    },
    /// Server status: version, user/root counts, and live metrics when available.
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
    /// The caller is not permitted this action (missing capability, or an
    /// actor-relative guard): 403.
    #[error("forbidden: {0}")]
    Forbidden(String),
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
            AdminCommand::Rescan
            | AdminCommand::RootsList
            | AdminCommand::RootsAdd { .. }
            | AdminCommand::RootsRemove { .. }
            | AdminCommand::LibraryRemove { .. }
            | AdminCommand::Status => Capability::LibraryManage,
            AdminCommand::Upload { .. } => Capability::LibraryUpload,
        }
    }

    /// Execute the command against `ctx`. Does NOT check capabilities; callers
    /// gate with [`authorize`] first (the CLI operator is implicitly `All`).
    pub fn run(self, ctx: &Ctx) -> Result<CommandOutput, CommandError> {
        match self {
            AdminCommand::UserAdd {
                name,
                password,
                caps,
            } => users::add(ctx, &name, &password, &caps),
            AdminCommand::UserList => users::list(ctx),
            AdminCommand::UserRemove { id } => users::remove(ctx, id),
            AdminCommand::UserPasswd { id, new_password } => users::passwd(ctx, id, &new_password),
            AdminCommand::UserSetCaps { id, caps } => users::set_caps(ctx, id, &caps),
            AdminCommand::Rescan => library::rescan(ctx),
            AdminCommand::RootsList => library::roots_list(ctx),
            AdminCommand::RootsAdd { path } => library::roots_add(ctx, path),
            AdminCommand::RootsRemove { path } => library::roots_remove(ctx, path),
            AdminCommand::Upload {
                source,
                root,
                subpath,
                rescan,
            } => library::upload(ctx, &source, root.as_deref(), subpath.as_deref(), rescan),
            AdminCommand::LibraryRemove { paths } => library::remove(ctx, &paths),
            AdminCommand::Status => library::status(ctx),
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
        Err(CommandError::Forbidden(format!(
            "requires capability {}",
            required.scope()
        )))
    }
}

/// First-run convenience for unattended (container) deploys: seed ONE
/// full-authority admin from `name`/`password` IFF the user store is currently
/// empty, returning whether a user was created. The very first user is always
/// granted `*` (see [`AdminCommand::UserAdd`]), so the seeded account is a full
/// admin regardless of the empty `caps`. A non-empty store is never touched, so
/// this is a safe no-op on every later start, and credentials supplied once are
/// not re-applied (rotate the password in the UI afterward).
pub fn bootstrap_admin_if_empty(
    users: &dyn UserStore,
    name: &str,
    password: &str,
) -> anyhow::Result<bool> {
    if !users.list().is_empty() {
        return Ok(false);
    }
    let ctx = Ctx {
        users,
        actor: Actor::Operator,
        rescan: None,
        roots: None,
        metrics: None,
    };
    AdminCommand::UserAdd {
        name: name.to_string(),
        password: password.to_string(),
        caps: Vec::new(),
    }
    .run(&ctx)
    .map_err(anyhow::Error::new)?;
    Ok(true)
}

/// serde default for a bool field that should default to `true` (serde's own
/// `bool` default is `false`). Used by `Upload::rescan`, so an HTTP body that
/// omits the field still rescans, matching the CLI's default.
fn default_true() -> bool {
    true
}

/// Minimum password length. A floor (not a complexity policy) so a
/// network-exposed admin can't be seeded with a one-character password; the
/// Argon2id hash and the per-IP login throttle do the rest.
pub(crate) const MIN_PASSWORD_LEN: usize = 8;

/// Reject a password shorter than [`MIN_PASSWORD_LEN`]. Shared by `user-add`,
/// `user-passwd`, the self-service change-password endpoint, and (via
/// `user-add`) the env admin bootstrap, so every path that sets a password
/// enforces the same floor. Length is counted in bytes, which only ever
/// over-counts multibyte input, so it never admits a shorter password.
pub(crate) fn validate_password(password: &str) -> Result<(), CommandError> {
    if password.len() < MIN_PASSWORD_LEN {
        return Err(CommandError::BadRequest(format!(
            "password must be at least {MIN_PASSWORD_LEN} characters"
        )));
    }
    Ok(())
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
            let caps = if rows.is_empty() {
                vec![Capability::All]
            } else {
                caps.to_vec()
            };
            let mut next = self.next.lock().unwrap();
            *next += 1;
            let id = *next;
            rows.push(UserView {
                id,
                name: user.to_string(),
                caps,
            });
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
                Some(u) => {
                    u.caps = caps.to_vec();
                    Ok(true)
                }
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
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: None,
            roots: None,
            metrics: None,
        };
        let out = AdminCommand::UserAdd {
            name: "bob".into(),
            password: "password".into(),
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
    fn bootstrap_seeds_a_full_admin_into_an_empty_store() {
        let users = MemUsers::default();
        let created = bootstrap_admin_if_empty(&users, "root", "password").unwrap();
        assert!(created, "an empty store is seeded");
        let rows = users.list();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "root");
        assert_eq!(
            rows[0].caps,
            vec![Capability::All],
            "the seeded first user is a full admin"
        );
    }

    #[test]
    fn bootstrap_is_a_noop_when_a_user_already_exists() {
        let users = MemUsers::default();
        users
            .add_user("existing", "pw", &[Capability::Stream])
            .unwrap();
        let created = bootstrap_admin_if_empty(&users, "root", "password").unwrap();
        assert!(!created, "a non-empty store is left untouched");
        assert_eq!(users.list().len(), 1, "no second user was added");
        assert!(
            users.list().iter().all(|u| u.name != "root"),
            "the bootstrap name was not created"
        );
    }

    #[test]
    fn user_remove_unknown_is_not_found() {
        let users = MemUsers::default();
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: None,
            roots: None,
            metrics: None,
        };
        let err = AdminCommand::UserRemove { id: 99 }.run(&ctx).unwrap_err();
        assert!(matches!(err, CommandError::NotFound));
    }

    #[test]
    fn user_add_duplicate_is_conflict() {
        let users = MemUsers::default();
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: None,
            roots: None,
            metrics: None,
        };
        AdminCommand::UserAdd {
            name: "a".into(),
            password: "password".into(),
            caps: vec![],
        }
        .run(&ctx)
        .unwrap();
        let err = AdminCommand::UserAdd {
            name: "a".into(),
            password: "password".into(),
            caps: vec![],
        }
        .run(&ctx)
        .unwrap_err();
        assert!(matches!(err, CommandError::Conflict(_)));
    }

    #[test]
    fn command_output_variants_serialize_to_json() {
        use crate::domain::ports::UserView;
        let outputs = vec![
            CommandOutput::UserCreated {
                id: 1,
                name: "a".into(),
                caps: vec![Capability::All],
            },
            CommandOutput::Users {
                users: vec![UserView {
                    id: 1,
                    name: "a".into(),
                    caps: vec![Capability::Stream],
                }],
            },
            CommandOutput::Done,
            CommandOutput::Rescanned { index_version: 2 },
            CommandOutput::Roots {
                roots: vec![std::path::PathBuf::from("/music")],
            },
            CommandOutput::Uploaded {
                path: std::path::PathBuf::from("/music/track.flac"),
                index_version: Some(3),
            },
            CommandOutput::Removed {
                removed: 2,
                index_version: Some(4),
            },
            CommandOutput::Status {
                version: "0.1.0".into(),
                user_count: 1,
                root_count: Some(1),
                metrics: None,
            },
        ];
        for o in &outputs {
            serde_json::to_string(o).expect("every CommandOutput variant must serialize to JSON");
        }
    }

    #[test]
    fn authorize_denies_without_the_cap_and_allows_all() {
        let cmd = AdminCommand::UserList;
        assert!(matches!(
            authorize(&cmd, &[Capability::Stream]),
            Err(CommandError::Forbidden(ref m)) if m.contains("users:manage")
        ));
        assert!(authorize(&cmd, &[Capability::All]).is_ok());
        assert!(authorize(&cmd, &[Capability::UsersManage]).is_ok());
    }

    #[test]
    fn a_non_admin_user_cannot_grant_caps_it_does_not_hold() {
        let users = MemUsers::default();
        users.add_user("admin", "pw", &[]).unwrap(); // first -> All
        let member = users
            .add_user("member", "pw", &[Capability::UsersManage])
            .unwrap();
        let ctx = Ctx {
            users: &users,
            actor: Actor::User {
                id: member,
                caps: vec![Capability::UsersManage],
            },
            rescan: None,
            roots: None,
            metrics: None,
        };
        // Try to create a user holding `*` while only holding users:manage.
        let err = AdminCommand::UserAdd {
            name: "x".into(),
            password: "password".into(),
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
        let member = users
            .add_user("member", "pw", &[Capability::UsersManage])
            .unwrap();
        let ctx = Ctx {
            users: &users,
            actor: Actor::User {
                id: member,
                caps: vec![Capability::UsersManage],
            },
            rescan: None,
            roots: None,
            metrics: None,
        };
        let err = AdminCommand::UserSetCaps {
            id: member,
            caps: vec![Capability::All],
        }
        .run(&ctx)
        .unwrap_err();
        assert!(matches!(err, CommandError::Forbidden(_)));
    }

    #[test]
    fn the_operator_may_grant_anything() {
        let users = MemUsers::default();
        users.add_user("admin", "pw", &[]).unwrap();
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: None,
            roots: None,
            metrics: None,
        };
        // Operator creates an all-capped user: allowed.
        AdminCommand::UserAdd {
            name: "x".into(),
            password: "password".into(),
            caps: vec![Capability::All],
        }
        .run(&ctx)
        .expect("operator may grant All");
    }

    #[test]
    fn a_users_manage_user_cannot_touch_the_all_operator() {
        let users = MemUsers::default();
        let admin = users.add_user("admin", "pw", &[]).unwrap(); // All
        let member = users
            .add_user("member", "pw", &[Capability::UsersManage])
            .unwrap();
        let ctx = Ctx {
            users: &users,
            actor: Actor::User {
                id: member,
                caps: vec![Capability::UsersManage],
            },
            rescan: None,
            roots: None,
            metrics: None,
        };
        // Cannot reset the admin's password, remove them, or re-cap them.
        assert!(matches!(
            AdminCommand::UserPasswd {
                id: admin,
                new_password: "password".into()
            }
            .run(&ctx)
            .unwrap_err(),
            CommandError::Forbidden(_)
        ));
        assert!(matches!(
            AdminCommand::UserRemove { id: admin }
                .run(&ctx)
                .unwrap_err(),
            CommandError::Forbidden(_)
        ));
        // Isolate the target-subset guard from the grant-subset guard: the
        // requested caps are a subset of what `member` holds, so only the
        // target being more privileged than the actor can be rejecting this.
        assert!(matches!(
            AdminCommand::UserSetCaps {
                id: admin,
                caps: vec![Capability::UsersManage]
            }
            .run(&ctx)
            .unwrap_err(),
            CommandError::Forbidden(_)
        ));
    }

    #[test]
    fn the_last_administrator_cannot_be_removed_or_downgraded() {
        let users = MemUsers::default();
        let admin = users.add_user("admin", "pw", &[]).unwrap(); // the only All holder
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: None,
            roots: None,
            metrics: None,
        };
        assert!(matches!(
            AdminCommand::UserRemove { id: admin }
                .run(&ctx)
                .unwrap_err(),
            CommandError::Conflict(_)
        ));
        assert!(matches!(
            AdminCommand::UserSetCaps {
                id: admin,
                caps: vec![Capability::Stream]
            }
            .run(&ctx)
            .unwrap_err(),
            CommandError::Conflict(_)
        ));
    }

    #[test]
    fn a_second_admin_lets_the_first_be_removed() {
        let users = MemUsers::default();
        let a = users.add_user("a", "pw", &[]).unwrap(); // All
        users.add_user("b", "pw", &[Capability::All]).unwrap(); // All (operator grants)
        let ctx = Ctx {
            users: &users,
            actor: Actor::Operator,
            rescan: None,
            roots: None,
            metrics: None,
        };
        AdminCommand::UserRemove { id: a }
            .run(&ctx)
            .expect("two admins -> one removable");
    }
}
