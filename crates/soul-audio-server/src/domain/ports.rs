/// The catalog the server serves: its current version and the baked index bytes, plus
/// resolving a track id to the file to stream.
pub trait IndexPort: Send + Sync {
    /// The catalog's current [`IndexVersion`](super::IndexVersion).
    fn version(&self) -> super::IndexVersion;
    /// The baked `.soulidx` bytes a client fetches to build its local catalog.
    fn index_bytes(&self) -> anyhow::Result<Vec<u8>>;
    /// Resolve a track id to the local file path to stream, or `None` if unknown.
    fn locate(&self, track_id: u32) -> Option<std::path::PathBuf>;

    /// The parsed lyrics for track `track_id` (a paired `.lrc`/`.txt` side file,
    /// else the embedded lyric tag), as the serde wire DTO a remote client
    /// deserializes, or `None` when the track has none or the id is unknown.
    /// Reads and parses a side file off disk. The default is `None`, for a port
    /// with no catalog behind it; the catalog-backed implementation overrides it.
    fn lyrics_for(&self, track_id: u32) -> Option<soul_player_backend::lyrics_dto::LyricsDto> {
        let _ = track_id;
        None
    }

    /// The baked catalog bytes and the version they belong to, read together.
    /// The default reads the two separately; a swappable implementation MUST
    /// override this to load a single snapshot so bytes and version agree.
    fn bytes_and_version(&self) -> anyhow::Result<(Vec<u8>, super::IndexVersion)> {
        Ok((self.index_bytes()?, self.version()))
    }
}

/// Byte access to the library's media files (the source for range streaming).
pub trait MediaStore: Send + Sync {
    /// Open a track file for seekable reading.
    fn open(&self, path: &std::path::Path) -> std::io::Result<Box<dyn ReadSeek>>;
    /// The track file's total length in bytes.
    fn len(&self, path: &std::path::Path) -> std::io::Result<u64>;
}

/// A readable + seekable + `Send` byte source (the object-safe handle [`MediaStore`] returns).
pub trait ReadSeek: std::io::Read + std::io::Seek + Send {}

impl<T: std::io::Read + std::io::Seek + Send> ReadSeek for T {}

use crate::capability::Capability;

/// A user as exposed to the admin surface: identity and capabilities, never
/// the password hash.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct UserView {
    /// The user's server-local id.
    pub id: super::UserId,
    /// The user's login name.
    pub name: String,
    /// The capabilities the user holds.
    pub caps: Vec<Capability>,
}

/// The user/credential store backing login and user provisioning.
pub trait UserStore: Send + Sync {
    /// Verify a username/password, returning the user id on success.
    fn verify(&self, user: &str, pass: &str) -> Option<super::UserId>;
    /// Create a user with `caps`. The first user ever created in an empty
    /// store is forced to `[Capability::All]` regardless of `caps`.
    fn add_user(
        &self,
        user: &str,
        pass: &str,
        caps: &[Capability],
    ) -> anyhow::Result<super::UserId>;
    /// All users (without password hashes), ascending by id.
    fn list(&self) -> Vec<UserView>;
    /// Remove a user by id. `Ok(false)` if no such user existed.
    fn remove(&self, id: super::UserId) -> anyhow::Result<bool>;
    /// Replace a user's capability set. `Ok(false)` if no such user existed.
    fn set_caps(&self, id: super::UserId, caps: &[Capability]) -> anyhow::Result<bool>;
    /// Replace a user's password. `Ok(false)` if no such user existed.
    fn set_password(&self, id: super::UserId, new_pass: &str) -> anyhow::Result<bool>;
}
