//! Renders the album "Scans" gallery (a role-ordered, reflowing thumbnail grid) from the
//! pure `scans::ScanModel`. Visualization only: ordering/counts live in `app/src/scans.rs`,
//! decode/caching in `app/src/scan_art.rs`. Each cell asks `State.scan_art` for its thumb;
//! while that decodes the cell is a muted placeholder box, and an undecodable scan (an
//! unsupported format or a decode failure) draws the broken-image icon. Clicking a cell
//! opens the fullscreen viewer (Task 5); this task stubs that to `open_scans_viewer`.
#![forbid(unsafe_code)]

use rune::{El, SurfaceFit, col, el, icon, row, text};
use soul_player_host::{ImageFormat, SideRole};

use crate::State;
use crate::scan_art::{self, Decode, Tier};
use crate::scans::{ScanItem, ScanModel, group_by_disc};
use crate::theme::Palette;
use crate::ui::{fx, radius, space, type_};
use crate::views::{grid, icons};

/// The target thumbnail cell size (logical points): the minimum column width the
/// responsive flow packs before it adds a column, and the decode target the cache
/// rasterizes to. Shared with `State::content_pane_w` so the pane sizing and the grid
/// agree on the smallest cell.
pub(crate) const CELL: f32 = 176.0;

/// The i18n key for a side's role caption (the cell's accessible label).
fn role_key(role: SideRole) -> &'static str {
    match role {
        SideRole::Front => "scans.role.front",
        SideRole::Back => "scans.role.back",
        SideRole::Booklet => "scans.role.booklet",
        SideRole::Medium => "scans.role.medium",
        SideRole::Tray => "scans.role.tray",
        SideRole::Obi => "scans.role.obi",
        SideRole::Spine => "scans.role.spine",
        SideRole::Liner => "scans.role.liner",
        SideRole::Sticker => "scans.role.sticker",
        SideRole::Poster => "scans.role.poster",
        SideRole::Matrix => "scans.role.matrix",
        SideRole::Box => "scans.role.box",
        // `misc`, not `other`: a `scans.role.other` key collides with the i18n tests'
        // plural-leaf detection (the `.one`/`.few`/`.other` suffix family convention).
        SideRole::Other => "scans.role.misc",
    }
}

/// The three visual states a scan cell can be in, decided purely from whether the cache
/// handed back a texture, whether that texture errored, and the scan's format. Factored
/// out of [`cell`] so the thumb/placeholder/broken branch is unit-tested without Rune
/// image handles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CellKind {
    /// A ready (or still-uploading) texture to draw.
    Thumb,
    /// The broken-image icon: an undecodable format, or a texture that failed to decode.
    Broken,
    /// The neutral muted box while the thumb is still being produced.
    Decoding,
}

/// The cell state for a request outcome: `(a texture came back, that texture errored,
/// the scan's format)`. An errored or absent-but-undecodable scan is Broken; an absent
/// decodable scan is still Decoding (its worker has not landed yet). Pure.
fn cell_kind(has_image: bool, image_errored: bool, format: Option<ImageFormat>) -> CellKind {
    match (has_image, image_errored) {
        (true, false) => CellKind::Thumb,
        (true, true) => CellKind::Broken,
        (false, _) => {
            if scan_art::decode_kind(format) == Decode::Broken {
                CellKind::Broken
            } else {
                CellKind::Decoding
            }
        }
    }
}

/// One scan cell: a fixed `cell_w`-wide box (its height from the scan's aspect ratio),
/// requesting its thumb from the cache and drawing the texture, a decoding placeholder,
/// or the broken-image icon. A press opens the fullscreen viewer at this scan, where
/// `idx` is this scan's position in the FULL role-ordered `model.items` (the viewer's
/// index space, Task 5), handed down by [`flow`] so no per-cell rescan is needed.
fn cell(
    s: &State,
    p: &Palette,
    scale: f32,
    model: &ScanModel,
    item: &ScanItem,
    idx: usize,
    cell_w: f32,
) -> El {
    let aspect = item
        .dims
        .map_or(1.0, |(w, h)| h as f32 / w as f32)
        .clamp(0.3, 3.0);
    let cell_h = cell_w * aspect;
    let host = s.host.clone();
    let app = s.app_handle.clone();
    let image = s
        .scan_art
        .request(Tier::Thumb, model.album, item, &host, app, scale, CELL);
    let album = model.album;
    let label = t!(role_key(item.role)).to_string();
    let base = el()
        .key(format!("scan-{}", item.index))
        .size(cell_w, cell_h)
        .radius(radius::SM)
        .fill(p.muted)
        .focusable(true)
        .role("button")
        .label(label)
        .hover(p.fg.alpha(fx::HOVER))
        .press(p.fg.alpha(fx::PRESS))
        .on_press(move |st: &mut State| crate::open_scans_viewer(st, album, idx));
    let errored = image.as_ref().is_some_and(|img| img.error().is_some());
    match cell_kind(image.is_some(), errored, item.format) {
        CellKind::Thumb => base.pixels_fit(
            image.expect("a Thumb cell has a texture").pixels(),
            SurfaceFit::Fit,
        ),
        CellKind::Broken => base
            .center()
            .child(icon(&icons::IMAGE_OFF, (cell_w * 0.35).round()).color(p.text_secondary)),
        // Decoding: the muted box is the placeholder (no child).
        CellKind::Decoding => base,
    }
}

/// A reflowing row of cells: the cell width fills `pane_w` evenly ([`grid::columns`]),
/// and `flex_wrap` wraps to fewer columns as the real container narrows. Each entry is
/// `(full-list position, scan)`, so the cell carries the viewer index without rescanning.
fn flow(
    s: &State,
    p: &Palette,
    scale: f32,
    model: &ScanModel,
    items: &[(usize, &ScanItem)],
    pane_w: f32,
) -> El {
    let (_cols, cell_w) = grid::columns(pane_w, CELL, space::GUTTER);
    let mut r = row()
        .key("scan-grid")
        .w_full()
        .flex_wrap()
        .gap(space::GUTTER);
    for &(idx, it) in items {
        r = r.child(cell(s, p, scale, model, it, idx, cell_w));
    }
    r
}

/// The album "Scans" section: a counted eyebrow over a reflowing thumbnail grid, split
/// into per-disc captioned rows for a multi-disc album. An empty model renders nothing
/// (its caller only invokes this for `Some(model)`, but guard anyway).
pub(crate) fn section(s: &State, p: &Palette, scale: f32, model: &ScanModel) -> El {
    if model.items.is_empty() {
        return el().key("scans-empty");
    }
    let pane_w = s.content_pane_w();
    let mut out = col()
        .key("scans-section")
        .w_full()
        .gap(space::GUTTER)
        .pt(space::SECTION)
        .child(
            text(crate::plural::tn("album.scans", model.items.len()))
                .font(type_::SECTION)
                .color(p.text_secondary),
        );
    if model.multi_disc {
        // The viewer indexes the FULL role-ordered list, so each grouped scan keeps its
        // absolute position. One pass builds the index -> position lookup (O(n) total).
        let pos: std::collections::HashMap<u32, usize> = model
            .items
            .iter()
            .enumerate()
            .map(|(i, it)| (it.index, i))
            .collect();
        for (disc, items) in group_by_disc(model) {
            let caption = if disc == 0 {
                // Disc 0 = whole-album scans (not tied to a disc): the generic count,
                // rendered through the plural family so "1 scan" is not "1 scans".
                crate::plural::tn("album.scans", items.len())
            } else {
                t!("album.disc", n => disc).to_string()
            };
            let positioned: Vec<(usize, &ScanItem)> =
                items.iter().map(|&it| (pos[&it.index], it)).collect();
            out = out
                .child(
                    text(caption)
                        .key(format!("scans-disc-{disc}"))
                        .font(type_::SECTION)
                        .color(p.text_secondary),
                )
                .child(flow(s, p, scale, model, &positioned, pane_w));
        }
    } else {
        let all: Vec<(usize, &ScanItem)> = model.items.iter().enumerate().collect();
        out = out.child(flow(s, p, scale, model, &all, pane_w));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_key_maps_every_side_role_to_its_i18n_key() {
        // Every variant resolves (a non-empty `scans.role.*` key), and a few anchor the
        // mapping so a reordering of the enum can't silently relabel a cell.
        for role in [
            SideRole::Front,
            SideRole::Back,
            SideRole::Booklet,
            SideRole::Medium,
            SideRole::Tray,
            SideRole::Obi,
            SideRole::Spine,
            SideRole::Liner,
            SideRole::Sticker,
            SideRole::Poster,
            SideRole::Matrix,
            SideRole::Box,
            SideRole::Other,
        ] {
            assert!(role_key(role).starts_with("scans.role."));
        }
        assert_eq!(role_key(SideRole::Front), "scans.role.front");
        assert_eq!(role_key(SideRole::Booklet), "scans.role.booklet");
        assert_eq!(role_key(SideRole::Box), "scans.role.box");
        // `Other` maps to `misc`, not the reserved `.other` plural-family suffix: the loose
        // `starts_with` above would not catch a regression to the colliding `scans.role.other`.
        assert_eq!(role_key(SideRole::Other), "scans.role.misc");
    }

    #[test]
    fn cell_kind_draws_thumb_only_for_a_ready_texture() {
        // A texture that came back without an error is the thumbnail.
        assert_eq!(
            cell_kind(true, false, Some(ImageFormat::Jpeg)),
            CellKind::Thumb
        );
    }

    #[test]
    fn cell_kind_is_broken_for_an_errored_texture_or_an_undecodable_format() {
        // A texture that errored (a corrupt supported-format image) draws the broken icon.
        assert_eq!(
            cell_kind(true, true, Some(ImageFormat::Jpeg)),
            CellKind::Broken
        );
        // No texture + a format with no in-tree decoder (AVIF/HEIC/unknown) is broken too:
        // the cache never fetches it, so it would otherwise sit as a placeholder forever.
        assert_eq!(
            cell_kind(false, false, Some(ImageFormat::Avif)),
            CellKind::Broken
        );
        assert_eq!(
            cell_kind(false, false, Some(ImageFormat::Heic)),
            CellKind::Broken
        );
        assert_eq!(cell_kind(false, false, None), CellKind::Broken);
    }

    #[test]
    fn cell_kind_is_decoding_while_a_supported_thumb_is_still_being_produced() {
        // No texture yet, but the format is decodable: the neutral placeholder, not broken.
        assert_eq!(
            cell_kind(false, false, Some(ImageFormat::Jpeg)),
            CellKind::Decoding
        );
        assert_eq!(
            cell_kind(false, false, Some(ImageFormat::Jxl)),
            CellKind::Decoding
        );
    }
}
