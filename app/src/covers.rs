//! The app's durable album-identity type.
//!
//! [`AlbumIdentity`] names the album a custom cover or the Task-12 legacy-cover
//! migration applies to. The on-disk custom-cover store this module used to
//! define (`CoverStore`) is retired: core's `CustomStore`, reached through the
//! `media` wrapper ([`crate::media::store_wrapper`]), now serves every
//! custom artist/album cover. `AlbumIdentity` itself is not a duplicate of
//! anything core owns - it is the app's own mapping from a grouped album to the
//! durable key ([`views::detail_page::entity_of_album`] maps it onward to
//! core's `AlbumKey`) - so it stays.
#![forbid(unsafe_code)]

/// An album's durable identity for its custom cover.
///
/// [`Uid`](Self::Uid) is the stable `.soulidx` v9 `(source_uid, album_uid)` pair:
/// it survives retags, renumbers and moves. [`Path`](Self::Path) keeps the pre-uid
/// [`soul_player_host::album_identity_key`] form (album folder + title), used only
/// for an ephemeral source (`source_uid == 0`, `Library::scan` / the
/// `SOUL_AUDIO_PLAYER_FOLDER` harness) and as the match key for migration / re-attach.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum AlbumIdentity {
    /// The durable album uid within its source.
    Uid { source_uid: u64, album_uid: u32 },
    /// A pre-uid path identity key (ephemeral source, or a migration match key).
    Path(String),
}

impl AlbumIdentity {
    /// Build a path-identity [`AlbumIdentity::Path`] from an
    /// [`soul_player_host::album_identity_key`] string.
    pub(crate) fn new(key: String) -> Self {
        Self::Path(key)
    }

    /// Whether this identity names a distinct album. A real uid always does; a
    /// title-only path fallback ([`soul_player_host::unlocated_album_identity_key`])
    /// is shared by every same-title album, so no cover is ever stored under one.
    pub(crate) fn is_located(&self) -> bool {
        match self {
            Self::Uid { .. } => true,
            Self::Path(key) => !soul_player_host::is_unlocated_album_identity_key(key),
        }
    }
}
