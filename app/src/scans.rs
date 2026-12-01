//! Pure, render-ready model of an album's side IMAGES (the "Scans" gallery).
//! No Rune/UI types, so the role/disc ordering and viewer index math are
//! unit-tested headlessly. Fed by `soul_player_host::album_side_views` (the
//! host resolves the catalog under its lock); `app/src/views/scans.rs` only
//! renders the result. Mirrors the pure-module shape of `app/src/covers.rs`.
#![forbid(unsafe_code)]
// The grid grouping (`group_by_disc`) and the per-item fields gain their callers in
// the Scans gallery grid (Phase 1 Task 4); the viewer index math (`next_index`/
// `prev_index`) is wired by the fullscreen viewer (Task 6) and carries a targeted
// `#[allow(dead_code)]` until then.

use std::cmp::Ordering;

use soul_player_host::{AlbumUidRef, ImageFormat, SideKind, SideRole, SideView};

/// One browsable scan (an album side file of `SideKind::Image`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ScanItem {
    /// The catalog/endpoint side index; retained through filtering (addresses `/v0/side/.../{index}`).
    pub index: u32,
    pub role: SideRole,
    /// 0 = whole album.
    pub disc: u8,
    pub format: Option<ImageFormat>,
    /// `None` when `0x0` (avif/heic) or unknown.
    pub dims: Option<(u16, u16)>,
    /// Album-root-relative, `/`-separated.
    pub name: String,
    /// xxh3-64 of bytes from core; `0` = not computed.
    pub content_key: u64,
    pub size: u64,
    pub mtime_s: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ScanModel {
    pub album: AlbumUidRef,
    /// Role-ranked, then disc, then natural name.
    pub items: Vec<ScanItem>,
    pub multi_disc: bool,
}

/// Fixed role rank (Front is the de-facto cover; booklets form the bulk; back/box last).
fn role_rank(role: SideRole) -> u8 {
    match role {
        SideRole::Front => 0,
        SideRole::Medium => 1,
        SideRole::Tray => 2,
        SideRole::Obi => 3,
        SideRole::Spine => 4,
        SideRole::Booklet => 5,
        SideRole::Liner => 6,
        SideRole::Back => 7,
        SideRole::Box => 8,
        SideRole::Sticker => 9,
        SideRole::Poster => 10,
        SideRole::Matrix => 11,
        SideRole::Other => 12,
    }
}

/// Natural compare so `booklet (2)` < `booklet (10)`.
fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut ca, mut cb) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (ca.peek().copied(), cb.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let na: String =
                    std::iter::from_fn(|| ca.next_if(|c| c.is_ascii_digit())).collect();
                let nb: String =
                    std::iter::from_fn(|| cb.next_if(|c| c.is_ascii_digit())).collect();
                let (va, vb) = (na.trim_start_matches('0'), nb.trim_start_matches('0'));
                match va.len().cmp(&vb.len()).then_with(|| va.cmp(vb)) {
                    Ordering::Equal => {}
                    ord => return ord,
                }
            }
            (Some(x), Some(y)) => {
                ca.next();
                cb.next();
                match x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase()) {
                    Ordering::Equal => {}
                    ord => return ord,
                }
            }
        }
    }
}

/// Build the role-ordered scan model from an album's side-file listing. `cover_side`
/// is the side-file index the album HEADER already shows as the cover (from
/// `soul_player_host::album_cover_side_index`): when it names a listed image side, that
/// side is dropped so the same picture is not shown twice (header + grid). `None` (an
/// embedded or absent cover) drops nothing. A non-image `cover_side` never matches, as
/// only `SideKind::Image` rows are kept.
pub(crate) fn build_scan_model(
    views: &[SideView],
    album: AlbumUidRef,
    cover_side: Option<u32>,
) -> ScanModel {
    let mut items: Vec<ScanItem> = views
        .iter()
        .filter(|v| v.kind == SideKind::Image)
        .filter(|v| Some(v.index) != cover_side)
        .map(|v| ScanItem {
            index: v.index,
            role: v.role,
            disc: v.disc,
            format: v.format,
            dims: (v.width > 0 && v.height > 0).then_some((v.width, v.height)),
            name: v.name.clone(),
            content_key: v.content_key,
            size: v.size,
            mtime_s: v.mtime_s,
        })
        .collect();
    items.sort_by(|a, b| {
        role_rank(a.role)
            .cmp(&role_rank(b.role))
            .then_with(|| a.disc.cmp(&b.disc))
            .then_with(|| natural_cmp(&a.name, &b.name))
            .then_with(|| a.index.cmp(&b.index))
    });
    let mut discs: Vec<u8> = items.iter().map(|i| i.disc).collect();
    discs.sort_unstable();
    discs.dedup();
    let multi_disc = discs.iter().any(|&d| d > 0) && discs.len() > 1;
    ScanModel {
        album,
        items,
        multi_disc,
    }
}

/// Grid disc sections, ascending disc number (disc 0 = whole-album group first).
pub(crate) fn group_by_disc(m: &ScanModel) -> Vec<(u8, Vec<&ScanItem>)> {
    let mut out: Vec<(u8, Vec<&ScanItem>)> = Vec::new();
    for it in &m.items {
        match out.iter_mut().find(|(d, _)| *d == it.disc) {
            Some((_, v)) => v.push(it),
            None => out.push((it.disc, vec![it])),
        }
    }
    out.sort_by_key(|(d, _)| *d);
    out
}

#[allow(dead_code)] // wired by the fullscreen viewer's Next control (Phase 1 Task 6)
pub(crate) fn next_index(cur: usize, len: usize, wrap: bool) -> usize {
    if len == 0 {
        return 0;
    }
    if cur + 1 < len {
        cur + 1
    } else if wrap {
        0
    } else {
        len - 1
    }
}

#[allow(dead_code)] // wired by the fullscreen viewer's Previous control (Phase 1 Task 6)
pub(crate) fn prev_index(cur: usize, len: usize, wrap: bool) -> usize {
    if len == 0 {
        return 0;
    }
    if cur > 0 {
        cur - 1
    } else if wrap {
        len - 1
    } else {
        0
    }
}

/// A stable digest of an album's side-file SET: the count folded with each row's
/// content stamp (its `content_key`, or a `(size, mtime_s)` mix when the core has not
/// hashed it yet) in index order. [`crate::State::scan_model`] keys its memo on this so a
/// side-file-only change (a scan added, removed, or re-saved while the tracks are
/// unchanged) invalidates the cache; the track-only `library_fingerprint` does not move
/// for such a change and would leave the Scans gallery stale.
pub(crate) fn side_set_digest(views: &[SideView]) -> u64 {
    let mut digest = views.len() as u64;
    for v in views {
        let stamp = if v.content_key != 0 {
            v.content_key
        } else {
            v.size.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ u64::from(v.mtime_s).rotate_left(32)
        };
        // A rolling FNV-style combine (order-sensitive over the stable side index),
        // so an add, a remove, a content change, or a reorder all flip the digest.
        digest = digest
            .wrapping_mul(0x0000_0100_0000_01B3)
            .wrapping_add(stamp)
            .wrapping_add(u64::from(v.index));
    }
    digest
}

#[cfg(test)]
mod tests {
    use super::*;
    use soul_player_host::{ImageFormat, SideKind, SideRole, SideView};

    fn img(index: u32, role: SideRole, disc: u8, name: &str, w: u16, h: u16) -> SideView {
        SideView {
            index,
            kind: SideKind::Image,
            role,
            disc,
            format: Some(ImageFormat::Jpeg),
            width: w,
            height: h,
            name: name.to_string(),
            content_key: 0,
            size: 100,
            mtime_s: 0,
        }
    }

    fn album() -> AlbumUidRef {
        AlbumUidRef {
            source_uid: 7,
            album_uid: 3,
        }
    }

    #[test]
    fn build_scan_model_filters_images_and_orders_role_then_disc_then_natural_name() {
        let views = vec![
            img(0, SideRole::Back, 0, "back.jpg", 1000, 1000),
            img(1, SideRole::Booklet, 0, "booklet (10).jpg", 1200, 1200),
            img(2, SideRole::Booklet, 0, "booklet (2).jpg", 1200, 1200),
            img(3, SideRole::Front, 0, "front.jpg", 1500, 1500),
            SideView {
                kind: SideKind::Info,
                ..img(4, SideRole::Other, 0, "notes.txt", 0, 0)
            },
        ];
        let m = build_scan_model(&views, album(), None);
        // Info dropped; Front first, Booklet natural-sorted (2 < 10), Back last.
        assert_eq!(
            m.items.iter().map(|i| i.index).collect::<Vec<_>>(),
            vec![3, 2, 1, 0]
        );
        assert_eq!(m.items[0].role, SideRole::Front);
        assert_eq!(m.items[0].dims, Some((1500, 1500)));
        assert!(!m.multi_disc);
        assert_eq!(m.album, album());
    }

    #[test]
    fn the_cover_side_file_is_dropped_but_an_embedded_or_absent_cover_drops_nothing() {
        let views = vec![
            img(3, SideRole::Front, 0, "front.jpg", 1500, 1500),
            img(0, SideRole::Back, 0, "back.jpg", 1000, 1000),
            img(1, SideRole::Booklet, 0, "booklet.jpg", 1200, 1200),
        ];
        // The header shows side 3 (the Front) as the album cover: it is dropped from the
        // grid, so the same picture is not shown twice. The rest survive, still ordered.
        let dropped = build_scan_model(&views, album(), Some(3));
        assert_eq!(
            dropped.items.iter().map(|i| i.index).collect::<Vec<_>>(),
            vec![1, 0],
            "the cover side is absent; Booklet then Back remain"
        );
        assert!(
            dropped.items.iter().all(|i| i.role != SideRole::Front),
            "the Front cover is gone from the grid"
        );
        // An embedded (or absent) cover names no side file: every image side stays.
        let kept = build_scan_model(&views, album(), None);
        assert_eq!(
            kept.items.len(),
            3,
            "no side is dropped for an embedded cover"
        );
        assert_eq!(kept.items[0].role, SideRole::Front, "the Front still leads");
    }

    #[test]
    fn avif_zero_dims_become_none_and_index_is_preserved_through_filtering() {
        let views = vec![SideView {
            format: Some(ImageFormat::Avif),
            ..img(5, SideRole::Front, 0, "f.avif", 0, 0)
        }];
        let m = build_scan_model(&views, album(), None);
        assert_eq!(m.items.len(), 1);
        assert_eq!(m.items[0].index, 5, "original side index is not renumbered");
        assert_eq!(m.items[0].dims, None);
    }

    #[test]
    fn multi_disc_is_set_and_group_by_disc_partitions_in_disc_order() {
        let views = vec![
            img(0, SideRole::Front, 1, "d1/front.jpg", 10, 10),
            img(1, SideRole::Booklet, 2, "d2/b.jpg", 10, 10),
            img(2, SideRole::Front, 0, "front.jpg", 10, 10),
        ];
        let m = build_scan_model(&views, album(), None);
        assert!(m.multi_disc);
        let groups = group_by_disc(&m);
        assert_eq!(
            groups.iter().map(|(d, _)| *d).collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
    }

    #[test]
    fn next_and_prev_clamp_and_wrap_at_both_ends_and_for_len_one() {
        assert_eq!(next_index(2, 3, false), 2); // clamp at last
        assert_eq!(next_index(2, 3, true), 0); // wrap at last
        assert_eq!(prev_index(0, 3, false), 0); // clamp at first
        assert_eq!(prev_index(0, 3, true), 2); // wrap at first
        assert_eq!(next_index(0, 1, false), 0);
        assert_eq!(prev_index(0, 1, true), 0);
    }

    #[test]
    fn side_set_digest_moves_on_add_remove_or_content_change_but_is_stable_otherwise() {
        let base = vec![img(0, SideRole::Front, 0, "front.jpg", 10, 10)];
        assert_eq!(
            side_set_digest(&base),
            side_set_digest(&base.clone()),
            "an unchanged side set keeps a stable digest"
        );
        let added = vec![
            img(0, SideRole::Front, 0, "front.jpg", 10, 10),
            img(1, SideRole::Booklet, 0, "booklet.jpg", 10, 10),
        ];
        assert_ne!(
            side_set_digest(&base),
            side_set_digest(&added),
            "an added side file moves the digest"
        );
        // A re-saved scan (same name, new bytes -> new content_key) moves the digest.
        let mut changed = base.clone();
        changed[0].content_key = 0xDEAD_BEEF;
        assert_ne!(
            side_set_digest(&base),
            side_set_digest(&changed),
            "a content change moves the digest"
        );
    }
}
