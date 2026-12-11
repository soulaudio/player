//! Flat-file-backed [`UserStore`](crate::domain::ports::UserStore) (and
//! [`RefreshStore`](crate::auth::refresh::RefreshStore)) adapter.
//!
//! Stores user credentials (Argon2id-hashed passwords) and rotating refresh
//! tokens (SHA-256 hashed, never the raw secret) as a small JSON file.
//! Access tokens are stateless, self-verifying JWTs minted by
//! [`Signer`](crate::auth::signer::Signer); this store never issues or
//! tracks one, so there's nothing bearer-token-shaped to persist or
//! invalidate here.
//!
//! This replaces a previous SQLite-backed store: the bundled C SQLite was
//! the subject of a security advisory with no patched `rusqlite` release
//! yet, and this project forbids `unsafe` and favors the smallest safe
//! dependency that does the job, for two users' worth of data, that's a
//! JSON file, not an embedded database.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

use anyhow::{Context, Result};
use argon2::Argon2;
use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use serde::{Deserialize, Serialize};

use crate::auth::refresh::{self, RefreshRecord, RefreshStore};
use crate::capability::Capability;
use crate::domain::UserId;
use crate::domain::ports::UserStore;
use crate::domain::ports::UserView;

/// One persisted user record.
#[derive(Clone, Serialize, Deserialize)]
struct UserRec {
    id: UserId,
    name: String,
    pass_hash: String,
    #[serde(default)]
    caps: Vec<Capability>,
    /// Reserved for a future Subsonic-compatibility shim; unused today.
    #[allow(
        dead_code,
        reason = "reserved field kept for forward/backward JSON compatibility \
                  with a future Subsonic-API shim; nothing reads it yet"
    )]
    subsonic_secret: Option<String>,
}

/// The store's full persisted state: `users` and `refresh` tokens. `refresh`
/// carries only SHA-256 hashes (see [`RefreshRecord`]), so it's safe, and
/// required for OAuth 2.1 rotation to survive a restart, to persist
/// durably. `#[serde(default)]` lets a store file written before refresh
/// tokens existed still load, with an empty refresh list.
#[derive(Default, Serialize, Deserialize)]
struct Store {
    users: Vec<UserRec>,
    #[serde(default)]
    refresh: Vec<RefreshRecord>,
    /// Monotonic id allocator: the next user id to hand out. Persisted so a
    /// removed user's id is NEVER reused by a later `add_user`. Reuse would let
    /// a stale reference (an un-revoked refresh token, say) bind to a different
    /// account than the one it was issued for. `0` on a store written before
    /// this field existed; `migrate` lifts it above the highest existing id on
    /// load, and `add_user` only ever advances it.
    #[serde(default)]
    next_id: UserId,
}

/// Flat-file user/credential store.
///
/// Concurrency note: the `Mutex` below only serializes access *within one
/// process*. Running the `soul-audio-server user add` CLI against the same store
/// file while a server process has it open is an unsupported edge, add
/// users with the server stopped, then (re)start it to pick up the file.
pub struct FileUsers {
    path: PathBuf,
    state: Mutex<Store>,
}

impl FileUsers {
    /// Opens the JSON user store at `path`, loading it if present. Does NOT
    /// create the file, it's only written on the first `add_user`, so
    /// pointing a fresh config at a path with no users yet doesn't leave an
    /// empty file sitting there until there's something to persist.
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
        let has_admin = state
            .users
            .iter()
            .any(|u| u.caps.contains(&Capability::All));
        if !has_admin {
            if let Some(lowest) = state.users.iter_mut().min_by_key(|u| u.id) {
                lowest.caps = vec![Capability::All];
                changed = true;
            }
        }
        // Keep the id allocator ahead of every existing id, so a store written
        // before `next_id` existed (or one whose highest-id user was since
        // removed) still only ever hands out fresh ids.
        let max_id = state.users.iter().map(|u| u.id).max().unwrap_or(0);
        if state.next_id <= max_id {
            state.next_id = max_id + 1;
            changed = true;
        }
        changed
    }

    fn hash_password(pass: &str) -> Result<String> {
        let salt = SaltString::generate(&mut OsRng);
        let hash = Argon2::default()
            .hash_password(pass.as_bytes(), &salt)
            .map_err(|e| anyhow::anyhow!("hashing password: {e}"))?;
        Ok(hash.to_string())
    }

    fn lock(&self) -> Result<MutexGuard<'_, Store>> {
        self.state
            .lock()
            .map_err(|_| anyhow::anyhow!("user store state lock poisoned"))
    }

    /// Serialize `store` and atomically replace the file at `self.path`:
    /// write to a sibling `.tmp` file, then `rename` into place, so a crash
    /// mid-write can never leave a half-written/corrupt store file behind.
    fn persist(&self, store: &Store) -> Result<()> {
        let json = serde_json::to_string_pretty(store).context("serializing user store")?;
        let tmp = self.path.with_extension("tmp");
        fs::write(&tmp, json).with_context(|| format!("writing {}", tmp.display()))?;
        fs::rename(&tmp, &self.path)
            .with_context(|| format!("finalizing user store {}", self.path.display()))?;
        Ok(())
    }
}

/// Drop refresh records whose idle window has elapsed
/// (`now - created_at >= REFRESH_MAX_IDLE_SECS`). Returns whether anything was
/// removed, so the caller can decide to persist. `saturating_sub` keeps a
/// backwards clock jump harmless: it reads as zero idle, i.e. not expired.
fn prune_expired_refresh(store: &mut Store, now: u64) -> bool {
    let before = store.refresh.len();
    store
        .refresh
        .retain(|r| now.saturating_sub(r.created_at) < refresh::REFRESH_MAX_IDLE_SECS);
    store.refresh.len() != before
}

/// A fixed, valid Argon2id PHC hash used only to equalize [`FileUsers::verify`]'s
/// timing for an unknown username. Computed once on first use; the password it
/// hashes is irrelevant (a real login's verify against it always fails), only its
/// cost matters, which matches a genuine wrong-password verify.
fn dummy_password_hash() -> &'static str {
    static DUMMY: OnceLock<String> = OnceLock::new();
    DUMMY.get_or_init(|| {
        let salt = SaltString::generate(&mut OsRng);
        Argon2::default()
            .hash_password(b"unused-dummy-password", &salt)
            .expect("hashing a constant password with default params and a fresh salt never fails")
            .to_string()
    })
}

impl UserStore for FileUsers {
    fn verify(&self, user: &str, pass: &str) -> Option<UserId> {
        let store = self.lock().ok()?;
        match store.users.iter().find(|u| u.name == user) {
            Some(rec) => {
                let parsed = PasswordHash::new(&rec.pass_hash).ok()?;
                Argon2::default()
                    .verify_password(pass.as_bytes(), &parsed)
                    .ok()?;
                Some(rec.id)
            }
            None => {
                // Unknown user: still run a verify against a fixed dummy hash so
                // the response takes the same time as a wrong-password attempt
                // on a real user. Returning early here (no Argon2 work) would be
                // a timing oracle that reveals which usernames exist (CWE-204
                // username enumeration).
                if let Ok(parsed) = PasswordHash::new(dummy_password_hash()) {
                    let _ = Argon2::default().verify_password(pass.as_bytes(), &parsed);
                }
                None
            }
        }
    }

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
        // Allocate from the monotonic counter, never by `max(existing) + 1`
        // (which would reuse a removed user's freed id). The `.max(...)` is a
        // belt-and-suspenders floor in case `next_id` was ever left stale-low.
        let id = store
            .next_id
            .max(store.users.iter().map(|u| u.id).max().unwrap_or(0) + 1);
        store.next_id = id + 1;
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
            // Revoke the removed user's sessions: drop every refresh token
            // bound to them, so a token the user still holds cannot keep
            // minting access (and, with ids now never reused, cannot later
            // bind to a different account either).
            store.refresh.retain(|r| r.user_id != id);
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
        // A password change ends the user's existing sessions: drop their
        // refresh tokens so a session established under the old password (or by
        // an attacker who prompted the reset) cannot outlive the change. The
        // caller re-authenticates with the new password to get a fresh session.
        store.refresh.retain(|r| r.user_id != id);
        self.persist(&store)?;
        Ok(true)
    }
}

impl RefreshStore for FileUsers {
    fn issue(&self, user: UserId, now: u64) -> Result<String> {
        let raw = refresh::generate_raw_token()?;
        let rec = RefreshRecord {
            token_sha256: refresh::sha256_hex(&raw),
            user_id: user,
            created_at: now,
        };

        let mut store = self.lock()?;
        prune_expired_refresh(&mut store, now);
        store.refresh.push(rec);
        self.persist(&store)?;
        Ok(raw)
    }

    fn consume_rotate(&self, raw: &str, now: u64) -> Option<(UserId, String)> {
        let hash = refresh::sha256_hex(raw);

        // Hold the lock across verify + delete-old + issue-new + persist so
        // a token can never be redeemed by two concurrent callers (no
        // double-spend of a rotated refresh token).
        let mut store = self.lock().ok()?;
        // Drop idle-expired records first: this enforces the max lifetime (an
        // expired token is then simply not found below) and bounds the store's
        // growth. Persist the prune even when the token itself is a miss, so an
        // abandoned record can't linger on disk forever.
        if prune_expired_refresh(&mut store, now) {
            let _ = self.persist(&store);
        }
        let idx = store.refresh.iter().position(|r| r.token_sha256 == hash)?;
        let user_id = store.refresh[idx].user_id;

        // Defense in depth: a refresh token whose user no longer exists must
        // not rotate (it would otherwise mint access for a vanished, or an
        // id-reused, account). `remove` already purges a deleted user's tokens,
        // so this guards legacy records and any future removal path that forgets
        // to; the orphan record is dropped on the way out.
        if !store.users.iter().any(|u| u.id == user_id) {
            store.refresh.remove(idx);
            let _ = self.persist(&store);
            return None;
        }
        store.refresh.remove(idx);

        let new_raw = refresh::generate_raw_token().ok()?;
        store.refresh.push(RefreshRecord {
            token_sha256: refresh::sha256_hex(&new_raw),
            user_id,
            created_at: now,
        });
        self.persist(&store).ok()?;
        Some((user_id, new_raw))
    }

    fn revoke(&self, raw: &str) -> bool {
        let hash = refresh::sha256_hex(raw);
        let Ok(mut store) = self.lock() else {
            return false;
        };

        let before = store.refresh.len();
        store.refresh.retain(|r| r.token_sha256 != hash);
        let revoked = store.refresh.len() != before;
        if revoked {
            let _ = self.persist(&store);
        }
        revoked
    }
}

#[cfg(test)]
mod tests {
    use super::FileUsers;
    use crate::auth::refresh::RefreshStore;
    use crate::capability::Capability;
    use crate::domain::ports::UserStore;

    #[test]
    fn refresh_tokens_rotate_revoke_and_never_persist_raw() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("u.json");
        let now = 1_000;

        let s = FileUsers::open(&path).unwrap();
        let uid = s.add_user("sessionuser", "pw", &[]).unwrap();
        let t1 = s.issue(uid, now).unwrap();

        let (user, t2) = s.consume_rotate(&t1, now).expect("t1 rotates");
        assert_eq!(user, uid);
        assert_ne!(t2, t1, "rotation must mint a new token");

        assert!(
            s.consume_rotate(&t1, now).is_none(),
            "old token must be invalid after rotation"
        );

        let (user2, t3) = s.consume_rotate(&t2, now).expect("t2 rotates");
        assert_eq!(user2, uid);
        assert_ne!(t3, t2);

        assert!(s.revoke(&t3), "revoke must report the token existed");
        assert!(
            s.consume_rotate(&t3, now).is_none(),
            "revoked token must not rotate"
        );

        // Issue one more token that should survive a reopen, proving
        // persistence across process restarts.
        let t4 = s.issue(uid, now).unwrap();
        drop(s);

        let s2 = FileUsers::open(&path).unwrap();
        let (user4, _t5) = s2
            .consume_rotate(&t4, now)
            .expect("surviving token rotates after reopen");
        assert_eq!(user4, uid);
        drop(s2);

        let raw_file = std::fs::read_to_string(&path).unwrap();
        assert!(
            !raw_file.contains(&t1),
            "raw refresh token must never appear in the on-disk store"
        );
    }

    #[test]
    fn a_refresh_token_idle_past_the_max_lifetime_is_rejected_and_pruned() {
        use crate::auth::refresh::{REFRESH_MAX_IDLE_SECS, sha256_hex};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("u.json");
        let s = FileUsers::open(&path).unwrap();
        let uid = s.add_user("idleuser", "pw", &[]).unwrap();

        let issued_at = 1_000_000;
        let stale = s.issue(uid, issued_at).unwrap();

        // A token still within its idle window rotates normally (sanity).
        let (_u, fresh) = s
            .consume_rotate(&stale, issued_at + 10)
            .expect("a token within the idle window rotates");

        // Long after the replacement was issued (idle past the max lifetime), it
        // no longer rotates...
        let way_later = issued_at + 10 + REFRESH_MAX_IDLE_SECS + 1;
        assert!(
            s.consume_rotate(&fresh, way_later).is_none(),
            "an idle-expired refresh token must not rotate"
        );
        // ...and the expired record is pruned from the store, not left to grow it.
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert!(
            !on_disk.contains(&sha256_hex(&fresh)),
            "the expired record is pruned from the on-disk store"
        );
    }

    #[test]
    fn add_user_then_verify_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let s = FileUsers::open(&dir.path().join("u.json")).unwrap();
        let id = s.add_user("alice", "hunter2", &[]).unwrap();
        assert_eq!(s.verify("alice", "hunter2"), Some(id));
        assert_eq!(s.verify("alice", "wrong"), None);
        assert_eq!(s.verify("nobody", "x"), None);
    }

    #[test]
    fn an_unknown_user_verify_runs_the_timing_equalizing_dummy_hash() {
        let dir = tempfile::tempdir().unwrap();
        let s = FileUsers::open(&dir.path().join("u.json")).unwrap();
        s.add_user("alice", "hunter2", &[]).unwrap();
        // Behaviour is unchanged: an unknown user is rejected.
        assert_eq!(s.verify("nobody", "whatever"), None);
        // The dummy hash the timing defense verifies against must be a valid,
        // parseable PHC string. A typo that made it unparseable would skip the
        // verify and silently reintroduce the username-enumeration timing oracle.
        assert!(
            super::PasswordHash::new(super::dummy_password_hash()).is_ok(),
            "the dummy hash must be a valid PHC string so the timing defense runs"
        );
    }

    #[test]
    fn add_user_rejects_duplicate_name() {
        let dir = tempfile::tempdir().unwrap();
        let s = FileUsers::open(&dir.path().join("u.json")).unwrap();
        s.add_user("alice", "hunter2", &[]).unwrap();
        assert!(s.add_user("alice", "different-pass", &[]).is_err());
    }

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
            .add_user(
                "carol",
                "pw",
                &[Capability::Stream, Capability::LibraryUpload],
            )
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

        assert!(
            s.set_caps(id, &[Capability::Stream, Capability::LibraryManage])
                .unwrap()
        );
        let caps = s.list().into_iter().find(|u| u.id == id).unwrap().caps;
        assert_eq!(caps, vec![Capability::Stream, Capability::LibraryManage]);

        assert!(s.set_password(id, "newpw").unwrap());
        assert_eq!(s.verify("dave", "newpw"), Some(id));

        assert!(s.remove(id).unwrap());
        assert!(!s.remove(id).unwrap(), "removing again reports not-found");
        assert!(
            !s.set_caps(id, &[]).unwrap(),
            "set_caps on a gone user is false"
        );
        assert!(!s.set_password(id, "x").unwrap());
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
        assert_eq!(
            u2.caps,
            vec![Capability::Stream],
            "others default to stream"
        );
    }

    #[test]
    fn remove_revokes_the_users_refresh_tokens() {
        use crate::auth::refresh::sha256_hex;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("u.json");
        let s = FileUsers::open(&path).unwrap();
        s.add_user("admin", "pw", &[]).unwrap(); // first -> All
        let victim = s.add_user("victim", "pw", &[Capability::Stream]).unwrap();

        let now = 1_000;
        let token = s.issue(victim, now).unwrap();

        assert!(s.remove(victim).unwrap(), "victim removed");
        assert!(
            s.consume_rotate(&token, now).is_none(),
            "a removed user's refresh token must not rotate"
        );
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert!(
            !on_disk.contains(&sha256_hex(&token)),
            "the removed user's refresh record must be purged from disk"
        );
    }

    #[test]
    fn user_ids_are_never_reused_after_removal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("u.json");
        let s = FileUsers::open(&path).unwrap();
        let a = s.add_user("a", "pw", &[]).unwrap(); // 1 (forced All)
        let b = s.add_user("b", "pw", &[Capability::Stream]).unwrap(); // 2
        let c = s.add_user("c", "pw", &[Capability::Stream]).unwrap(); // 3
        assert_eq!((a, b, c), (1, 2, 3));

        assert!(s.remove(c).unwrap());
        let d = s.add_user("d", "pw", &[Capability::Stream]).unwrap();
        assert_eq!(d, 4, "a new user must not reuse the removed highest id");

        // The high-water mark survives a reopen: remove the new highest, reopen,
        // add again, and the id still must not be reused.
        assert!(s.remove(d).unwrap());
        drop(s);
        let s = FileUsers::open(&path).unwrap();
        let e = s.add_user("e", "pw", &[Capability::Stream]).unwrap();
        assert_eq!(e, 5, "the id allocator's high-water mark survives a reopen");
    }

    #[test]
    fn set_password_revokes_existing_refresh_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("u.json");
        let s = FileUsers::open(&path).unwrap();
        let uid = s.add_user("u", "pw", &[]).unwrap();
        let now = 1_000;
        let token = s.issue(uid, now).unwrap();

        assert!(s.set_password(uid, "newpw").unwrap());
        assert!(
            s.consume_rotate(&token, now).is_none(),
            "a password change must invalidate the user's existing sessions"
        );
    }

    #[test]
    fn consume_rotate_rejects_a_token_whose_user_does_not_exist() {
        use crate::auth::refresh::sha256_hex;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("u.json");
        let s = FileUsers::open(&path).unwrap();
        s.add_user("real", "pw", &[]).unwrap();

        // A refresh record bound to a user id that never existed: belt-and-
        // suspenders against legacy data or any removal path that forgets to
        // purge. (`issue` does not validate the user, so this is reachable.)
        let now = 1_000;
        let orphan = s.issue(999_999, now).unwrap();
        assert!(
            s.consume_rotate(&orphan, now).is_none(),
            "a token bound to a non-existent user must not rotate"
        );
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert!(
            !on_disk.contains(&sha256_hex(&orphan)),
            "the orphan record must be pruned on the rejected rotation"
        );
    }
}
