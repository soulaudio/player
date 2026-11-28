use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum MediaKey {
    TrackEmbedded(u32),
    Artist {
        cover_id: u32,
        seed: Option<u64>,
    },
    CustomCover(std::path::PathBuf),
    Generated(u64),
    Scan {
        source_uid: u64,
        album_uid: u32,
        index: u32,
        stamp: u64,
    },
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

/// Stamp for sources with no content_key (covers from `host.art`): hash the encoded bytes.
pub(crate) fn bytes_stamp(bytes: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

/// Target longest-side pixels for a tier (device px), clamped like `scan_art`.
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
