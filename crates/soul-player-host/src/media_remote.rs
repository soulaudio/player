//! The host-side `RemoteMediaSource`: bridges core's blocking fetch trait to
//! `PlayerHandle`'s existing remote cover/side plumbing. Core calls these on decode
//! worker threads; each method swallows the index-skew + auth retries the host methods
//! already perform and collapses `anyhow::Result<SideBytes>` to `Option<EncodedImage>`
//! (a `None` means "no such art, or the fetch failed", per the trait contract).

use soul_player_backend::AlbumUidRef;

use crate::PlayerHandle;
use crate::media::{EncodedImage, RemoteMediaSource};

/// A thumb size requested from the server for a scan side. Core's `fetch_side` carries
/// no `px` (unlike `fetch_cover`), so pick the server's top snap bucket; the decode pool
/// downscales to the display tier afterward.
const SIDE_THUMB_PX: u32 = 1024;

/// A `RemoteMediaSource` backed by a `PlayerHandle`.
pub struct HostRemote {
    handle: PlayerHandle,
}

impl HostRemote {
    /// Wrap `handle`'s existing remote cover/side plumbing as a `RemoteMediaSource`.
    #[must_use]
    pub fn new(handle: PlayerHandle) -> Self {
        Self { handle }
    }
}

impl RemoteMediaSource for HostRemote {
    fn fetch_cover(&self, source_uid: u64, album_uid: u32, px: u32) -> Option<EncodedImage> {
        let album = AlbumUidRef {
            source_uid,
            album_uid,
        };
        let sb = self.handle.cover_thumb(album, px).ok()?;
        Some(EncodedImage {
            bytes: sb.bytes,
            mime: sb.mime,
        })
    }

    fn fetch_side(&self, source_uid: u64, album_uid: u32, index: u32) -> Option<EncodedImage> {
        let album = AlbumUidRef {
            source_uid,
            album_uid,
        };
        // Prefer the server-rendered JPEG thumb (cheap, already a built-in format); fall
        // back to the original bytes (sniffed mime) if the server cannot thumbnail it.
        let sb = match self.handle.side_thumb(album, index, SIDE_THUMB_PX) {
            Ok(sb) => sb,
            Err(_) => self.handle.side_bytes(album, index).ok()?,
        };
        Some(EncodedImage {
            bytes: sb.bytes,
            mime: sb.mime,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_remote_is_object_safe_and_send_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<HostRemote>();
        // Object-safety: it must be usable as the trait object MediaStore holds.
        fn takes_dyn(_: std::sync::Arc<dyn crate::media::RemoteMediaSource>) {}
        let handle = crate::PlayerHandle::offline();
        takes_dyn(std::sync::Arc::new(HostRemote::new(handle)));
    }

    #[test]
    fn a_local_album_fetch_yields_none() {
        // No remotes active: cover_thumb/side_thumb return Err internally, collapsed to None.
        let handle = crate::PlayerHandle::offline();
        let remote = HostRemote::new(handle);
        assert!(remote.fetch_cover(0xABCD, 7, 256).is_none());
        assert!(remote.fetch_side(0xABCD, 7, 0).is_none());
    }
}
