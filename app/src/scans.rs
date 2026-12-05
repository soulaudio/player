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

/// The identity used to recognize a duplicate scan: the core content hash when it was computed
/// (`content_key != 0`, an exact xxh3-64 of the bytes), else the `(size, (width, height),
/// normalized basename)` tuple. For multi-MB photographic scans the size + recorded dimensions
/// together are an extremely strong duplicate signal, but NOT strong enough alone to risk silently
/// erasing a genuinely different low-entropy picture (e.g. a flat-color divider scan) that happens
/// to share a cover's exact byte size and dims; the normalized basename (see [`normalized_basename`])
/// corroborates that the two sides are really the same picture (a plain name and its `Disc N - `
/// prefixed copy normalize to the same basename). `None` when neither a hash nor dimensions are
/// known, which is never treated as a duplicate (an un-hashed AVIF/HEIC with no decoded header is
/// kept as-is, never collapsed).
#[derive(Clone, PartialEq, Eq, Hash)]
enum DupKey {
    Content(u64),
    SizeDims(u64, u16, u16, String),
}

fn dup_key(item: &ScanItem) -> Option<DupKey> {
    if item.content_key != 0 {
        Some(DupKey::Content(item.content_key))
    } else {
        item.dims.map(|(w, h)| {
            DupKey::SizeDims(item.size, w, h, normalized_basename(&item.name).to_string())
        })
    }
}

/// [`dup_key`] computed straight from a raw [`SideView`] (used to recognize copies of the header
/// cover before it is filtered out). `0x0` dims are treated as unknown, exactly like [`dup_key`].
fn view_dup_key(v: &SideView) -> Option<DupKey> {
    if v.content_key != 0 {
        Some(DupKey::Content(v.content_key))
    } else if v.width > 0 && v.height > 0 {
        Some(DupKey::SizeDims(
            v.size,
            v.width,
            v.height,
            normalized_basename(&v.name).to_string(),
        ))
    } else {
        None
    }
}

/// Normalizes a side's album-root-relative, `/`-separated `name` to a comparable basename: the
/// last `/`-segment, with a leading `Disc <digits> - ` token stripped case-insensitively (the
/// real-world shape `"Disc 1 - cover.jpg"` -> `"cover.jpg"`). Used to corroborate the `(size,
/// dims)` duplicate fallback, so two different low-entropy scans that happen to share an exact
/// byte size and decoded dimensions are never merged as the same picture; the genuine duplicate
/// shape (a plain name and its `Disc N - ` prefixed copy) still normalizes to the same basename.
/// Total and panic-free: a name with no matching prefix, or no `/`, is returned unchanged.
fn normalized_basename(name: &str) -> &str {
    let base = name.rsplit('/').next().unwrap_or(name);
    strip_disc_prefix(base)
}

/// Strips a leading `Disc <digits> - ` token from `s` (case-insensitive on the `Disc`/`disc`
/// letters), else returns `s` unchanged. Byte-index-free (walks `chars()` and slices only at
/// `char::len_utf8` boundaries), so it never panics on non-ASCII input.
fn strip_disc_prefix(s: &str) -> &str {
    let mut consumed = 0usize;
    let mut chars = s.chars();
    for expected in "disc ".chars() {
        match chars.next() {
            Some(c) if c.to_ascii_lowercase() == expected => consumed += c.len_utf8(),
            _ => return s,
        }
    }
    let after_literal = &s[consumed..];
    let digits_len: usize = after_literal
        .chars()
        .take_while(char::is_ascii_digit)
        .map(char::len_utf8)
        .sum();
    if digits_len == 0 {
        return s;
    }
    let after_digits = &after_literal[digits_len..];
    after_digits.strip_prefix(" - ").unwrap_or(s)
}

/// Whether `a` is a better surviving representative of a duplicate set than `b`: the lower `disc`,
/// then the shorter `name`, then the lower `index`. So the plain disc-0 `front.jpg` outranks its
/// `Disc 1 - front.jpg` copy (lower disc), and among same-disc copies the shorter/earlier name.
fn is_better_rep(a: &ScanItem, b: &ScanItem) -> bool {
    (a.disc, a.name.len(), a.index) < (b.disc, b.name.len(), b.index)
}

/// Drop content-duplicate sides in place, keeping one representative per duplicate set (chosen by
/// [`is_better_rep`]). Two sides collapse only when their [`dup_key`] is equal, so sides with
/// DIFFERENT non-zero `content_key`s (genuinely distinct content) are never merged, a side whose
/// identity cannot be confirmed (no hash, no dims) is always kept, and under the `(size, dims)`
/// fallback (`content_key == 0`) two sides collapse only when their normalized basenames ALSO
/// match (folded into `dup_key`'s `SizeDims` variant), so two different same-size/dims scans with
/// different names are never falsely merged. Order-preserving for the survivors (the caller sorts
/// them afterwards).
fn dedup_same_content(items: &mut Vec<ScanItem>) {
    use std::collections::HashMap;
    // The current best surviving index per duplicate key; updated as a better representative is
    // found so a third copy always compares against the winner so far.
    let mut rep: HashMap<DupKey, usize> = HashMap::new();
    let mut keep = vec![true; items.len()];
    for i in 0..items.len() {
        let Some(key) = dup_key(&items[i]) else {
            continue; // identity unconfirmable: never a duplicate
        };
        match rep.get(&key).copied() {
            None => {
                rep.insert(key, i);
            }
            Some(j) => {
                if is_better_rep(&items[i], &items[j]) {
                    keep[j] = false;
                    rep.insert(key, i);
                } else {
                    keep[i] = false;
                }
            }
        }
    }
    let mut i = 0;
    items.retain(|_| {
        let k = keep[i];
        i += 1;
        k
    });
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
    // The album header already shows the cover, so the cover side file AND any byte-identical COPY
    // of it (e.g. a `Disc 1 - cover.jpg` sitting beside the plain `cover.jpg` the header names) are
    // dropped from the grid: the cover picture is shown once, in the header, and never again in the
    // gallery. Without this, a copy of the cover under a disc prefix would survive the by-index drop
    // and form a lone bogus "Disc N" group of the album cover. The equality is `view_dup_key`, whose
    // `(size, dims)` fallback (`content_key == 0`, the local-scan reality) also requires the two
    // sides' NORMALIZED BASENAMES to match (see `normalized_basename`): a hash match alone is exact
    // identity and needs no name corroboration, but a size+dims match alone is not strong enough to
    // drop a side with ZERO survivors, so a genuinely different low-entropy scan (a flat-color
    // divider) that happens to share the cover's exact byte size and dims is never erased.
    let cover_key = cover_side
        .and_then(|ci| {
            views
                .iter()
                .find(|v| v.index == ci && v.kind == SideKind::Image)
        })
        .and_then(view_dup_key);
    let mut items: Vec<ScanItem> = views
        .iter()
        .filter(|v| v.kind == SideKind::Image)
        // `ScanItem.index` is the IMAGE-ORDINAL (the position among the album's IMAGE sides),
        // which is exactly what core's `nth_image_side` counts to serve + disk-key the scan,
        // NOT the absolute side index. Enumerate BEFORE the cover drop so each surviving scan
        // keeps the ordinal core expects. (An album whose image sides sit AFTER per-track
        // lyric/cue sides, e.g. a lone `Images/cover.png` at a high absolute index, otherwise
        // asked core for a nonexistent high image index and got a blank cell.)
        .enumerate()
        .filter(|(_, v)| {
            // A 0-byte image side (a truncated/empty `cover.png` seen in the wild) can never
            // decode to pixels, so drop it outright rather than show a permanently-blank cell.
            // The ordinal still counts it (enumerate ran first, and core's `nth_image_side`
            // counts it too), so the survivors stay aligned with what core serves.
            v.size > 0
                && Some(v.index) != cover_side
                && (cover_key.is_none() || view_dup_key(v) != cover_key)
        })
        .map(|(img_ord, v)| ScanItem {
            index: img_ord as u32,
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
    // Collapse sides that are the SAME picture before sorting, so a scan physically present more
    // than once (a library with byte-identical `front.jpg` and `Disc 1 - front.jpg` copies) is
    // shown once and decoded once, and an album whose only "second disc" was duplicate files
    // collapses back to a single flat grid. The surviving `items` are what `multi_disc` is then
    // recomputed from, and what the viewer pages. Runs on the RAW side set that `side_set_digest`
    // already summarized, so the change-detector digest is unaffected.
    dedup_same_content(&mut items);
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

    // Distinct `size` per index so two genuinely-distinct fixtures never alias on the content
    // dedup's `(size, dims)` fallback (`content_key` stays 0, the local-scan reality): a test that
    // WANTS a duplicate sets a matching `size`/`content_key` explicitly (see the dedup tests).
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
            size: 100 + u64::from(index),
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
            vec![2, 1],
            "the cover side is absent; Booklet then Back remain (image-ordinals, \
             counting the dropped Front at ordinal 0)"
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
    fn avif_zero_dims_become_none_and_index_is_the_image_ordinal() {
        let views = vec![SideView {
            format: Some(ImageFormat::Avif),
            ..img(5, SideRole::Front, 0, "f.avif", 0, 0)
        }];
        let m = build_scan_model(&views, album(), None);
        assert_eq!(m.items.len(), 1);
        assert_eq!(
            m.items[0].index, 0,
            "the lone image is renumbered to image-ordinal 0 (what core's nth_image_side \
             counts), NOT its absolute side index 5"
        );
        assert_eq!(m.items[0].dims, None);
    }

    #[test]
    fn a_zero_byte_image_side_is_dropped_but_still_counts_toward_the_ordinal() {
        // A truncated/empty `cover.png` (0 bytes, seen in the wild) can never decode, so it must
        // not produce a permanently-blank grid cell. But it is still a `SideKind::Image` to core's
        // `nth_image_side`, so a REAL scan after it must keep the ordinal that COUNTS the empty
        // one, or core would serve the wrong file for that cell.
        let empty = SideView {
            size: 0,
            ..img(0, SideRole::Front, 0, "cover.png", 0, 0)
        };
        let real = img(1, SideRole::Booklet, 0, "booklet.jpg", 1200, 1200);
        let m = build_scan_model(&[empty, real], album(), None);
        assert_eq!(
            m.items.iter().map(|i| i.index).collect::<Vec<_>>(),
            vec![1],
            "the empty image is gone; the booklet survives at image-ordinal 1 (core still counts \
             the empty side as image 0)"
        );
        assert_eq!(m.items[0].role, SideRole::Booklet);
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
    fn same_content_key_across_discs_collapses_to_the_lower_disc_and_is_single_disc() {
        // The same picture carries the SAME non-zero content hash under two different disc
        // attributions (a byte-identical file listed plain and under a `Disc 1 - ` prefix). It
        // collapses to ONE survivor, the lower-disc copy, and with no genuine second disc left the
        // album is single-disc.
        let mut plain = img(0, SideRole::Front, 0, "front.jpg", 4000, 3000);
        plain.content_key = 0xFEED_BEEF;
        let mut disc1 = img(1, SideRole::Front, 1, "Disc 1 - front.jpg", 4000, 3000);
        disc1.content_key = 0xFEED_BEEF; // identical bytes -> identical hash
        let m = build_scan_model(&[plain, disc1], album(), None);
        assert_eq!(
            m.items.iter().map(|i| i.index).collect::<Vec<_>>(),
            vec![0],
            "the duplicate collapses to the lower-disc (plain) representative"
        );
        assert_eq!(m.items[0].disc, 0, "the surviving copy is the disc-0 one");
        assert!(
            !m.multi_disc,
            "with the duplicate second disc gone the album is single-disc"
        );
    }

    #[test]
    fn zero_content_key_duplicates_collapse_on_size_and_dims() {
        // The real-library shape: a local scan carries NO content hash (`content_key == 0`), so the
        // duplicate is recognized by identical `(size, dims)`. A disc-0 `front.jpg` and a disc-1
        // `Disc 1 - front.jpg` of the same byte size and dimensions collapse to the disc-0 one.
        let mut plain = img(0, SideRole::Front, 0, "front.jpg", 4072, 2716);
        plain.size = 5_123_456;
        let mut disc1 = img(1, SideRole::Front, 1, "Disc 1 - front.jpg", 4072, 2716);
        disc1.size = 5_123_456; // byte-identical copy
        // A genuinely different booklet (different size) must survive alongside the collapse.
        let mut booklet = img(2, SideRole::Booklet, 0, "booklet (1).jxl", 4072, 2716);
        booklet.size = 6_000_000;
        let m = build_scan_model(&[plain, disc1, booklet], album(), None);
        assert_eq!(
            m.items.iter().map(|i| i.index).collect::<Vec<_>>(),
            vec![0, 2],
            "the duplicate front collapses to disc 0; the distinct booklet is kept"
        );
        assert!(!m.multi_disc, "the only 'disc 1' was a duplicate file");
    }

    #[test]
    fn a_copy_of_the_header_cover_is_dropped_so_it_is_not_shown_in_a_bogus_disc_group() {
        // The header cover is `cover.jpg` (disc 0); a byte-identical `Disc 1 - cover.jpg` (disc 1,
        // same size + dims, no content hash) sits beside it. Dropping only the cover BY INDEX would
        // leave the disc-1 copy to form a lone bogus "Disc 1" group of the album cover; the content-
        // aware drop removes it too, so the gallery shows neither and stays single-disc.
        let mut cover = img(3, SideRole::Front, 0, "cover.jpg", 2000, 2000);
        cover.size = 198_917;
        let mut disc1_cover = img(4, SideRole::Front, 1, "Disc 1 - cover.jpg", 2000, 2000);
        disc1_cover.size = 198_917; // byte-identical copy of the header cover
        let mut booklet = img(0, SideRole::Booklet, 0, "booklet.jxl", 3000, 2000);
        booklet.size = 500_000;
        let m = build_scan_model(&[cover, disc1_cover, booklet], album(), Some(3));
        assert_eq!(
            m.items.iter().map(|i| i.index).collect::<Vec<_>>(),
            vec![2],
            "both the header cover and its disc-1 copy are gone; only the booklet remains \
             (image-ordinal 2: the two dropped covers are still images 0 and 1 to core)"
        );
        assert!(!m.multi_disc, "no bogus disc-1 cover group survives");
    }

    #[test]
    fn a_scan_sharing_the_covers_size_and_dims_but_a_different_name_is_not_dropped_as_a_cover_copy()
    {
        // The header cover is `cover.jpg`; a GENUINELY DIFFERENT scan (`sticker.jpg`, a flat-color
        // divider in the real-world case) happens to share its exact byte size AND decoded dims
        // (`content_key == 0`, so the match is pure `(size, dims)`). Dropping it as a cover copy
        // would erase a real picture with ZERO survivors; the normalized-basename corroboration
        // means a (size, dims) match alone, with a non-matching name, is not a cover copy.
        let mut cover = img(3, SideRole::Front, 0, "cover.jpg", 2000, 2000);
        cover.size = 198_917;
        let mut sticker = img(0, SideRole::Sticker, 0, "sticker.jpg", 2000, 2000);
        sticker.size = 198_917; // same size+dims as the cover, but a different picture
        let m = build_scan_model(&[cover, sticker], album(), Some(3));
        assert_eq!(
            m.items.iter().map(|i| i.index).collect::<Vec<_>>(),
            vec![1],
            "the sticker survives: a (size,dims) match alone, without a matching name, is not a \
             cover copy (image-ordinal 1: the dropped cover is still image 0 to core)"
        );
        assert_eq!(m.items[0].role, SideRole::Sticker);
    }

    #[test]
    fn two_distinct_same_size_dims_scans_with_different_names_are_not_merged() {
        // Same `(size, dims)`, `content_key == 0` (no core hash), but genuinely DIFFERENT pictures
        // (different basenames, no `Disc N - ` relationship between them): the general dedup's
        // `(size, dims)` fallback must not merge them away.
        let mut a = img(0, SideRole::Booklet, 0, "insert-a.jpg", 1800, 1200);
        a.size = 777_000;
        let mut b = img(1, SideRole::Booklet, 0, "insert-b.jpg", 1800, 1200);
        b.size = 777_000; // coincidentally identical size+dims, but a DIFFERENT scan
        let m = build_scan_model(&[a, b], album(), None);
        assert_eq!(
            m.items.iter().map(|i| i.index).collect::<Vec<_>>(),
            vec![0, 1],
            "different basenames: never falsely merged despite identical (size, dims)"
        );
    }

    #[test]
    fn a_parenthesized_booklet_name_and_its_disc_prefixed_copy_still_collapse() {
        // The real duplicate shape, with a parenthesized filename: `booklet (1).jxl` and its
        // `Disc 1 - ` prefixed copy normalize to the SAME basename (`booklet (1).jxl`), so they
        // still collapse to one survivor even with the added name corroboration.
        let mut plain = img(0, SideRole::Booklet, 0, "booklet (1).jxl", 3000, 2000);
        plain.size = 6_000_000;
        let mut disc1 = img(
            1,
            SideRole::Booklet,
            1,
            "Disc 1 - booklet (1).jxl",
            3000,
            2000,
        );
        disc1.size = 6_000_000; // byte-identical copy, Disc-prefixed name
        let m = build_scan_model(&[plain, disc1], album(), None);
        assert_eq!(
            m.items.iter().map(|i| i.index).collect::<Vec<_>>(),
            vec![0],
            "the Disc-prefixed copy normalizes to the same basename and still collapses"
        );
        assert!(!m.multi_disc, "the only 'disc 1' was a duplicate file");
    }

    #[test]
    fn is_better_rep_ties_break_by_name_length_then_by_index() {
        // Same disc: a shorter name outranks a longer one, even when the longer-named side has the
        // lower index (the name-length leg is checked before the index leg).
        let short_name_higher_index = ScanItem {
            index: 9,
            role: SideRole::Front,
            disc: 0,
            format: Some(ImageFormat::Jpeg),
            dims: None,
            name: "ab.jpg".to_string(),
            content_key: 0,
            size: 1,
            mtime_s: 0,
        };
        let long_name_lower_index = ScanItem {
            index: 1,
            name: "abcdefgh.jpg".to_string(),
            ..short_name_higher_index
        };
        assert!(
            is_better_rep(&short_name_higher_index, &long_name_lower_index),
            "same disc: the shorter name wins even against a lower index"
        );
        assert!(
            !is_better_rep(&long_name_lower_index, &short_name_higher_index),
            "the longer name never outranks the shorter one on the same disc"
        );

        // Same disc AND the same name length: the lower index wins.
        let lower_index = ScanItem {
            index: 2,
            name: "abc.jpg".to_string(),
            ..short_name_higher_index
        };
        let higher_index = ScanItem {
            index: 7,
            name: "xyz.jpg".to_string(), // same length as "abc.jpg"
            ..short_name_higher_index
        };
        assert!(
            is_better_rep(&lower_index, &higher_index),
            "same disc, same name length: the lower index wins"
        );
        assert!(
            !is_better_rep(&higher_index, &lower_index),
            "the higher index never outranks the lower one once disc and name length tie"
        );
    }

    #[test]
    fn a_genuine_multi_disc_album_with_distinct_content_is_not_collapsed() {
        // A GENUINE multi-disc album: a disc-1 front and a disc-2 front of the SAME role and dims
        // but DIFFERENT content (distinct non-zero hashes). They must BOTH survive, and the album
        // stays multi-disc: a different-content pair is never a duplicate.
        let mut d1 = img(0, SideRole::Front, 1, "Disc 1 - front.jpg", 3000, 3000);
        d1.content_key = 0xAAAA_0001;
        let mut d2 = img(1, SideRole::Front, 2, "Disc 2 - front.jpg", 3000, 3000);
        d2.content_key = 0xBBBB_0002; // different bytes -> different hash
        let m = build_scan_model(&[d1, d2], album(), None);
        assert_eq!(
            m.items.len(),
            2,
            "distinct-content discs are never collapsed"
        );
        assert!(m.multi_disc, "two genuine discs remain multi-disc");
        let groups = group_by_disc(&m);
        assert_eq!(
            groups.iter().map(|(d, _)| *d).collect::<Vec<_>>(),
            vec![1, 2]
        );
    }

    #[test]
    fn an_unconfirmable_side_without_a_hash_or_dims_is_never_collapsed() {
        // Two AVIF sides with no computed hash AND no decoded dimensions (0x0 -> dims None) share a
        // byte size by coincidence; with no way to confirm they are the same picture, both are kept
        // (the dedup refuses to guess on size alone).
        let a = SideView {
            format: Some(ImageFormat::Avif),
            size: 2048,
            ..img(0, SideRole::Front, 0, "a.avif", 0, 0)
        };
        let b = SideView {
            format: Some(ImageFormat::Avif),
            size: 2048,
            ..img(1, SideRole::Back, 0, "b.avif", 0, 0)
        };
        let m = build_scan_model(&[a, b], album(), None);
        assert_eq!(
            m.items.len(),
            2,
            "unknown-dims, unhashed sides are not collapsed on size alone"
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
