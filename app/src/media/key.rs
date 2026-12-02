#[cfg(test)]
use std::collections::hash_map::DefaultHasher;
#[cfg(test)]
use std::hash::{Hash, Hasher};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum MediaKey {
    /// A track's cover: its embedded picture if it carries one, else the generated cover for
    /// `seed` (album, then artist), else nothing. The `seed` folds the old `has_art`-probe branch
    /// into the module: a view requests this ONE key and gets the best tier instantly, with the
    /// embedded-vs-generated decision (and its blocking `host.art` read) resolved on the worker.
    // `#[allow(dead_code)]`: Task 10 rewired `playlists.rs`'s `playlist_cover` (the last
    // production constructor, via the old `MediaCache::art_confirmed`) onto
    // `media_v2.art_confirmed`'s `MediaRequest::TrackCover`, leaving no production constructor
    // for this variant (only `MediaCache::art_confirmed`/`image` and this module's/
    // `playlists.rs`'s tests still build it). Temporary until Task 13 deletes this enum
    // outright, same as `Artist`/`Generated` above.
    #[allow(dead_code)]
    TrackEmbedded {
        id: u32,
        seed: Option<u64>,
    },
    // `#[allow(dead_code)]`: Task 9 moved `player.rs`'s `artist_cover` off this variant onto
    // `MediaRequest::ArtistAvatar`; it is still matched by `mod.rs`'s own retained logic/tests
    // but, with `player.rs` rewired, no production call site constructs it anymore. Temporary
    // until Task 10/11 rewires the remaining `s.media.image` call sites (or Task 13 deletes this
    // enum outright), per the Task 9 brief's documented fallback for this exact situation.
    #[allow(dead_code)]
    Artist {
        cover_id: u32,
        seed: Option<u64>,
    },
    CustomCover(std::path::PathBuf),
    /// A seed-only generated cover with no backing track: the deterministic seed-art a page
    /// whose subject has neither a track nor a stored cover falls back to (the Genre detail,
    /// whose art is always derived from its name). Track-backed pages instead fold the
    /// `host.art`-else-generated decision into `TrackEmbedded`/`Artist`.
    // `#[allow(dead_code)]`: Task 10 rewired `detail_page.rs`'s Generated hero onto
    // `MediaRequest::Generated` (via `media_v2`), leaving no production constructor for this
    // variant (only this module's own tests build it now). Temporary until Task 13 deletes this
    // enum outright, same as `Artist`/`AlbumCover` above.
    #[allow(dead_code)]
    Generated(u64),
    // `#[allow(dead_code)]`: Task 10 rewired the scans grid/viewer + the `--scene` warm driver
    // onto `media_v2`'s own `scan_image`, so no production code constructs this variant anymore
    // (only the retired `MediaCache::scan_image` below and this module's tests). Temporary until
    // Task 13 deletes this enum.
    #[allow(dead_code)]
    Scan {
        source_uid: u64,
        album_uid: u32,
        index: u32,
        stamp: u64,
    },
    // `#[allow(dead_code)]`: same as `Artist` above - `player.rs`'s `remote_album_cover` moved
    // onto `MediaRequest::AlbumCover`, leaving no production constructor for this variant until
    // Task 10/11 rewires the rest (`albums.rs`/`media_card.rs` currently only mention it in
    // comments).
    #[allow(dead_code)]
    AlbumCover {
        source_uid: u64,
        album_uid: u32,
        stamp: u64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Tier {
    Placeholder,
    Thumb,
    Full,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct DisplaySize {
    pub px: f32,
    pub scale: f32,
}

/// The display-size to tier rule: a grid/tile (<= 512 device px) draws Thumb; a larger
/// request (the scan viewer / zoom) draws Full. Placeholder is never *requested*, only
/// *served* from the ThumbHash cache while a real tier loads.
pub(crate) fn tier_for(want: DisplaySize) -> Tier {
    if (want.px * want.scale).round() <= 512.0 {
        Tier::Thumb
    } else {
        Tier::Full
    }
}

/// Invalidation stamp: core's content hash when present, else a cheap (size, mtime) mix.
pub(crate) fn mix_stamp(content_key: u64, size: u64, mtime_s: u32) -> u64 {
    if content_key != 0 {
        content_key
    } else {
        size.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (u64::from(mtime_s).rotate_left(32))
    }
}

/// Hash arbitrary encoded bytes to a stamp. Test-only: production sources all stamp from an
/// in-memory id / content hash / stat (see `MediaCache::stamp_for`) rather than hashing bytes
/// on the UI thread (the nav-instant change), so this only backs the cache tests that need a
/// distinct, repeatable stamp from a byte seed.
#[cfg(test)]
pub(crate) fn bytes_stamp(bytes: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

/// Fold a Thumb-tier target (a continuous 64..512) to one of a few canonical buckets, so the
/// disk key is size-aware without storing a distinct file per pixel size: a 128px tile and a
/// 480px tile get separate entries, and a bigger stored thumb is never served for a tiny
/// request (or vice versa).
pub(crate) fn size_bucket(target_px: u32) -> u32 {
    match target_px {
        0..=128 => 128,
        129..=256 => 256,
        _ => 512,
    }
}

/// The disk-cache key: fold the content stamp together with the thumb-size bucket, so the same
/// cover drawn at two display sizes keys to two on-disk entries (`try_disk` can never serve a
/// stale-resolution thumb). XOR with a per-bucket constant: bijective in the content (different
/// covers still separate) and distinct per bucket (different sizes separate).
pub(crate) fn disk_stamp(content_stamp: u64, target_px: u32) -> u64 {
    content_stamp ^ u64::from(size_bucket(target_px)).wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

/// Target longest-side pixels for a tier (device px), clamped to the grid / viewer tiers.
pub(crate) fn target_px(tier: Tier, want: DisplaySize) -> u32 {
    let dev = (want.px * want.scale).round();
    match tier {
        Tier::Placeholder => 32,
        Tier::Thumb => dev.clamp(64.0, 512.0) as u32,
        Tier::Full => 8192u32.min((dev as u32).max(1024)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_wants_thumb_viewer_wants_full() {
        assert_eq!(
            tier_for(DisplaySize {
                px: 160.0,
                scale: 2.0
            }),
            Tier::Thumb
        ); // 320 dev px
        assert_eq!(
            tier_for(DisplaySize {
                px: 40.0,
                scale: 2.0
            }),
            Tier::Thumb
        );
        assert_eq!(
            tier_for(DisplaySize {
                px: 2048.0,
                scale: 2.0
            }),
            Tier::Full
        );
    }

    #[test]
    fn stamp_prefers_content_key_then_mixes_size_mtime() {
        assert_eq!(mix_stamp(0xABCD, 10, 20), 0xABCD);
        assert_ne!(mix_stamp(0, 10, 20), mix_stamp(0, 11, 20));
        assert_ne!(bytes_stamp(b"a"), bytes_stamp(b"b"));
    }

    #[test]
    fn size_bucket_rounds_to_canonical_tiers() {
        assert_eq!(size_bucket(64), 128);
        assert_eq!(size_bucket(128), 128);
        assert_eq!(size_bucket(129), 256);
        assert_eq!(size_bucket(256), 256);
        assert_eq!(size_bucket(257), 512);
        assert_eq!(size_bucket(512), 512);
    }

    #[test]
    fn disk_stamp_is_size_aware() {
        let content = bytes_stamp(b"same-cover");
        // 40 dev px -> Thumb target 64 -> bucket 128; 320 dev px -> target 320 -> bucket 512.
        let small = disk_stamp(
            content,
            target_px(
                Tier::Thumb,
                DisplaySize {
                    px: 40.0,
                    scale: 1.0,
                },
            ),
        );
        let large = disk_stamp(
            content,
            target_px(
                Tier::Thumb,
                DisplaySize {
                    px: 160.0,
                    scale: 2.0,
                },
            ),
        );
        assert_ne!(
            small, large,
            "different thumb sizes key to different entries"
        );
        assert_ne!(
            small, content,
            "size-folded key never aliases the raw stamp"
        );
        assert_ne!(large, content);
        // Same bucket is stable; different content still separates within a bucket.
        let small2 = disk_stamp(
            content,
            target_px(
                Tier::Thumb,
                DisplaySize {
                    px: 50.0,
                    scale: 1.0,
                },
            ),
        );
        assert_eq!(small, small2, "the same size bucket keys identically");
        assert_ne!(
            disk_stamp(bytes_stamp(b"other-cover"), 128),
            small,
            "different content separates within one bucket"
        );
    }

    #[test]
    fn target_px_clamps_per_tier() {
        assert_eq!(
            target_px(
                Tier::Placeholder,
                DisplaySize {
                    px: 160.0,
                    scale: 2.0
                }
            ),
            32
        );
        assert_eq!(
            target_px(
                Tier::Thumb,
                DisplaySize {
                    px: 160.0,
                    scale: 2.0
                }
            ),
            320
        );
        assert_eq!(
            target_px(
                Tier::Thumb,
                DisplaySize {
                    px: 10.0,
                    scale: 1.0
                }
            ),
            64
        );
        assert!(
            target_px(
                Tier::Full,
                DisplaySize {
                    px: 40.0,
                    scale: 1.0
                }
            ) >= 1024
        );
    }
}
