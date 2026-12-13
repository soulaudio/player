//! `Services`: the use-case layer the protocol adapter calls into.
//!
//! Composes the three ports ([`IndexPort`], [`MediaStore`], [`UserStore`])
//! behind a handful of methods that *are* the server's behavior, auth,
//! catalog, streaming, so the (forthcoming) HTTP adapter has no business
//! logic of its own, only wire framing.

use std::io;

use super::ports::{IndexPort, MediaStore, ReadSeek, UserStore};
use super::{DomainError, IndexVersion, UserId};
use crate::capability::Capability;

/// The use-case layer: one instance per running server, generic over the
/// concrete port adapters so tests can swap in fakes.
pub struct Services<I, M, U> {
    /// The catalog/index port adapter.
    pub index: I,
    /// The media-byte store adapter (track files).
    pub media: M,
    /// The user/credential store adapter.
    pub users: U,
}

impl<I: IndexPort, M: MediaStore, U: UserStore> Services<I, M, U> {
    /// The current catalog bytes plus the version they were baked at.
    pub fn index(&self) -> Result<(Vec<u8>, IndexVersion), DomainError> {
        Ok(self.index.bytes_and_version()?)
    }

    /// Open a track for streaming by catalog id: resolves the id to a path
    /// via the index, then opens it through the media store. An id the
    /// index doesn't recognize maps to [`DomainError::NotFound`].
    pub fn open_track(&self, id: u32) -> Result<(Box<dyn ReadSeek>, u64), DomainError> {
        let path = self.index.locate(id).ok_or(DomainError::NotFound)?;
        let reader = self.media.open(&path).map_err(io_err)?;
        let len = self.media.len(&path).map_err(io_err)?;
        Ok((reader, len))
    }

    /// The parsed lyrics for track `id` as the serde wire DTO, or `None` when
    /// the track has no lyrics or the id is unknown. Reads and parses a side
    /// file off disk, so the HTTP adapter serves it as a one-shot JSON body.
    pub fn lyrics_for(&self, id: u32) -> Option<soul_player_backend::lyrics_dto::LyricsDto> {
        self.index.lyrics_for(id)
    }

    /// The capabilities held by `user`, or an empty set if the user no longer
    /// exists. Used at token-mint time to stamp the access token's scope.
    pub fn caps_of(&self, user: UserId) -> Vec<Capability> {
        self.users
            .list()
            .into_iter()
            .find(|u| u.id == user)
            .map(|u| u.caps)
            .unwrap_or_default()
    }

    /// The login name for `user`, or `None` if the user no longer exists.
    pub fn name_of(&self, user: UserId) -> Option<String> {
        self.users
            .list()
            .into_iter()
            .find(|u| u.id == user)
            .map(|u| u.name)
    }

    /// Replace `user`'s password. Returns `false` if the user no longer exists.
    pub fn set_password(&self, user: UserId, new_pass: &str) -> anyhow::Result<bool> {
        self.users.set_password(user, new_pass)
    }
}

/// Lift an [`io::Error`] into [`DomainError::Other`] (via `anyhow`).
fn io_err(e: io::Error) -> DomainError {
    DomainError::Other(e.into())
}

/// OAuth-flow use cases: credential verification (minting the actual access
/// token is `/token`'s job, via [`crate::auth::signer::Signer`], not this
/// store), plus the refresh-token lifecycle. Bounded on
/// [`RefreshStore`] in addition to [`UserStore`] because, unlike the
/// `/v0` native protocol, the `/authorize`/`/token`/`/revoke` endpoints
/// need durable, rotating refresh tokens, which only a store backing both
/// traits (`FileUsers`) can provide.
impl<I: IndexPort, M: MediaStore, U> Services<I, M, U>
where
    U: UserStore + crate::auth::refresh::RefreshStore,
{
    /// Verify a username/password pair, returning the matched user without
    /// issuing a token, the `/authorize` login form only needs a yes/no
    /// answer before minting an OAuth authorization code.
    pub fn verify_credentials(&self, user: &str, pass: &str) -> Option<UserId> {
        self.users.verify(user, pass)
    }

    /// Issue a fresh refresh token for `user`.
    pub fn issue_refresh(&self, user: UserId, now: u64) -> anyhow::Result<String> {
        self.users.issue(user, now)
    }

    /// Redeem-and-rotate a refresh token: verify `raw`, invalidate it, and
    /// mint its replacement in one atomic step.
    pub fn rotate_refresh(&self, raw: &str, now: u64) -> Option<(UserId, String)> {
        self.users.consume_rotate(raw, now)
    }

    /// Revoke a refresh token. The caller (RFC 7009's `/revoke`) always
    /// responds `200` regardless of this method's result, it exists so the
    /// handler doesn't need to know the store's internals, not so it can
    /// branch on whether the token existed.
    pub fn revoke_refresh(&self, raw: &str) -> bool {
        self.users.revoke(raw)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::io::Read;
    use std::path::{Path, PathBuf};

    use super::*;

    /// In-memory [`IndexPort`] fake: a fixed map of track id -> path.
    struct FakeIndex {
        version: IndexVersion,
        bytes: Vec<u8>,
        tracks: HashMap<u32, PathBuf>,
    }

    impl IndexPort for FakeIndex {
        fn version(&self) -> IndexVersion {
            self.version
        }

        fn index_bytes(&self) -> anyhow::Result<Vec<u8>> {
            Ok(self.bytes.clone())
        }

        fn locate(&self, track_id: u32) -> Option<PathBuf> {
            self.tracks.get(&track_id).cloned()
        }
    }

    /// An [`IndexPort`] whose `version`/`index_bytes` deliberately disagree
    /// with its `bytes_and_version` override, standing in for a swappable
    /// index caught mid-rescan between the two separate loads. Proves
    /// `Services::index` reads the single composed pair, not the two
    /// separate methods, by making those two paths return provably
    /// different answers.
    struct FakeSkewedIndex;

    impl IndexPort for FakeSkewedIndex {
        fn version(&self) -> IndexVersion {
            IndexVersion(999)
        }

        fn index_bytes(&self) -> anyhow::Result<Vec<u8>> {
            Ok(b"stale separate-read bytes".to_vec())
        }

        fn locate(&self, _track_id: u32) -> Option<PathBuf> {
            None
        }

        fn bytes_and_version(&self) -> anyhow::Result<(Vec<u8>, IndexVersion)> {
            Ok((b"fresh composed bytes".to_vec(), IndexVersion(42)))
        }
    }

    /// In-memory [`UserStore`] fake: one fixed user.
    struct FakeUsers {
        user: &'static str,
        pass: &'static str,
        user_id: UserId,
    }

    impl UserStore for FakeUsers {
        fn verify(&self, user: &str, pass: &str) -> Option<UserId> {
            (user == self.user && pass == self.pass).then_some(self.user_id)
        }

        fn add_user(
            &self,
            _user: &str,
            _pass: &str,
            _caps: &[crate::capability::Capability],
        ) -> anyhow::Result<UserId> {
            anyhow::bail!("not needed by these tests")
        }

        fn list(&self) -> Vec<crate::domain::ports::UserView> {
            Vec::new()
        }

        fn remove(&self, _id: UserId) -> anyhow::Result<bool> {
            Ok(false)
        }

        fn set_caps(
            &self,
            _id: UserId,
            _caps: &[crate::capability::Capability],
        ) -> anyhow::Result<bool> {
            Ok(false)
        }

        fn set_password(&self, _id: UserId, _new_pass: &str) -> anyhow::Result<bool> {
            Ok(false)
        }
    }

    /// [`MediaStore`] fake over the real filesystem (a temp file), reusing
    /// `std::fs` here is simplest and still exercises the real `Read`/`Seek`
    /// path the protocol adapter will stream from.
    struct FakeMedia;

    impl MediaStore for FakeMedia {
        fn open(&self, path: &Path) -> io::Result<Box<dyn ReadSeek>> {
            Ok(Box::new(std::io::BufReader::new(std::fs::File::open(
                path,
            )?)))
        }

        fn len(&self, path: &Path) -> io::Result<u64> {
            Ok(std::fs::metadata(path)?.len())
        }
    }

    const TRACK_BYTES: &[u8] = b"fake track bytes for streaming test";

    /// Describe an `open_track` result for a panic message, without requiring
    /// `Debug` on the success payload (`Box<dyn ReadSeek>` has none).
    fn describe(result: Result<(Box<dyn ReadSeek>, u64), DomainError>) -> String {
        match result {
            Ok(_) => "Ok(..)".to_string(),
            Err(e) => format!("Err({e})"),
        }
    }

    fn services() -> (Services<FakeIndex, FakeMedia, FakeUsers>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let track_path = dir.path().join("track-1.flac");
        std::fs::write(&track_path, TRACK_BYTES).unwrap();

        let mut tracks = HashMap::new();
        tracks.insert(1, track_path);

        let services = Services {
            index: FakeIndex {
                version: IndexVersion(7),
                bytes: b"index bytes".to_vec(),
                tracks,
            },
            media: FakeMedia,
            users: FakeUsers {
                user: "alice",
                pass: "hunter2",
                user_id: 42,
            },
        };
        (services, dir)
    }

    #[test]
    fn index_returns_bytes_and_version() {
        let (services, _dir) = services();
        let (bytes, version) = services.index().unwrap();
        assert_eq!(bytes, b"index bytes");
        assert_eq!(version, IndexVersion(7));
    }

    /// `Services::index` must call `IndexPort::bytes_and_version` (the
    /// single composed read), not combine separate `index_bytes`/`version`
    /// calls itself. Regression guard for the `/v0/index` ETag/body skew
    /// window: a swappable index that rescans between two separate loads
    /// could otherwise serve stale bytes under a fresh ETag.
    #[test]
    fn index_returns_the_composed_pair_not_two_separate_reads() {
        let services = Services {
            index: FakeSkewedIndex,
            media: FakeMedia,
            users: FakeUsers {
                user: "alice",
                pass: "hunter2",
                user_id: 42,
            },
        };
        let (bytes, version) = services.index().unwrap();
        assert_eq!(bytes, b"fresh composed bytes");
        assert_eq!(version, IndexVersion(42));
    }

    #[test]
    fn open_track_rejects_unknown_id() {
        let (services, _dir) = services();
        match services.open_track(999) {
            Err(DomainError::NotFound) => {}
            other => panic!("expected NotFound, got {}", describe(other)),
        }
    }

    #[test]
    fn open_track_returns_matching_bytes_and_len_for_a_known_id() {
        let (services, _dir) = services();
        let (mut reader, len) = services.open_track(1).unwrap();

        let mut buf = Vec::new();
        reader.read_to_end(&mut buf).unwrap();

        assert_eq!(buf, TRACK_BYTES);
        assert_eq!(len, TRACK_BYTES.len() as u64);
    }
}
