//! Renders the album "Scans" gallery (a role-ordered, reflowing thumbnail grid) and its
//! fullscreen [`overlay`] viewer from the pure `scans::ScanModel`. Visualization only:
//! ordering/counts live in `app/src/scans.rs`, decode/caching in the `app/src/media` module, and
//! the open/close, prefetch and keyboard driving (`viewer_key`) in `app/src/main.rs`. Each
//! grid cell asks `State.media` for its thumb; while that decodes the cell is a muted
//! placeholder box, and an undecodable scan (an unsupported format or a decode failure) draws
//! the broken-image icon. Clicking a cell calls `open_scans_viewer`; [`overlay`] then draws
//! the chosen scan fit to the viewport over a dimmed modal backdrop, with Close / Previous /
//! Next controls, a caption, a focus trap and keyboard navigation.
#![forbid(unsafe_code)]

use rune::{Color, Cursor, El, SurfaceFit, col, el, icon, row, text};
use soul_player_host::{ImageFormat, SideRole};

use crate::State;
use crate::media::{self, DisplaySize, decode::Decode};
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
            if media::decode::decode_kind(format) == Decode::Broken {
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
    // While the fullscreen viewer is open it occludes the whole album page. Keep the
    // cell's BOX mounted (so the grid's height, and the album scroll offset, stay put and
    // the page never jumps to the top when the viewer opens) but draw NO image surface and
    // carry no hit target: Rune paints `pixels_fit` GPU surfaces in a later pass that would
    // otherwise bleed through the viewer's dimmed scrim at full brightness.
    if s.scans_viewer.is_some() {
        return el()
            .key(format!("scan-{}", item.index))
            .size(cell_w, cell_h)
            .radius(radius::SM)
            .fill(p.muted);
    }
    let host = s.host.clone();
    let app = s.app_handle.clone();
    let frame = s.media.scan_image(
        item,
        model.album,
        &host,
        app,
        DisplaySize { px: CELL, scale },
    );
    let image = frame.full;
    // The ThumbHash placeholder (a tiny blurred preview) the media slice already returned; drawn
    // while the sharp thumb is still decoding so a revisit fills instantly instead of flashing a
    // muted box. Reading the already-returned frame does no I/O or decode (the arch boundary).
    let placeholder = frame.placeholder;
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
        // Decoding: paint the blurred ThumbHash placeholder when one is cached (a revisit, where
        // the disk sidecar already produced it) so the cell fills instantly and refines to the
        // sharp thumb; fall back to the muted box when no placeholder exists yet.
        CellKind::Decoding => match placeholder {
            Some(ph) => base.pixels_fit(ph.pixels(), SurfaceFit::Fit),
            None => base,
        },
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
        // Breathing room below the last grid row so it never butts against the window
        // bottom (the scroll viewport's own padding does not extend past the last child).
        .pb(space::SECTION)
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

/// The viewer stage's image aspect ratio (width / height) and its native-size caps in
/// logical points. Prefers the scan's recorded pixel dimensions; falls back to the decoded
/// texture's size. The caps are the native size in points (pixels / scale), so the stage's
/// `aspect_fit` box downscales a large scan to fit the viewport but never upscales a small
/// one past its own pixels. Pure, so the fit math is unit-tested without Rune image handles.
fn stage_caps(dims: Option<(u16, u16)>, tex_w: u32, tex_h: u32, scale: f32) -> (f32, f32, f32) {
    let (w, h) = match dims {
        Some((w, h)) if w > 0 && h > 0 => (f32::from(w), f32::from(h)),
        _ => (tex_w.max(1) as f32, tex_h.max(1) as f32),
    };
    let scale = scale.max(1.0);
    (w / h, w / scale, h / scale)
}

/// One round viewer control (previous / next): a 44pt hit target drawing `glyph`, white when
/// enabled and muted when not. A disabled control (at a clamped end of the gallery) is inert:
/// not focusable, with no hover, press or action.
fn nav_button(
    key: &'static str,
    glyph: &'static rune::Icon,
    enabled: bool,
    p: &Palette,
    on: impl Fn(&mut State) + 'static,
) -> El {
    let mut b = el()
        .key(key)
        .size(44.0, 44.0)
        .center()
        .radius(radius::MD)
        .role("button")
        .label(t!(key).to_string())
        .child(icon(glyph, 24.0).color(if enabled {
            Color::WHITE
        } else {
            p.text_secondary
        }));
    if enabled {
        b = b
            .focusable(true)
            .cursor(Cursor::Pointer)
            .hover(Color::WHITE.alpha(fx::HOVER))
            .press(Color::WHITE.alpha(fx::PRESS))
            .on_press(on);
    } else {
        // A disabled control still absorbs its own press, so a click on the greyed arrow
        // does not fall through to the backdrop (`scans-viewer`'s `on_press`) and close the
        // viewer. It carries no handler, so the press does nothing.
        b = b.hit();
    }
    b
}

/// The fullscreen scan viewer: the scan at `State::scans_viewer.cur` fit to the viewport over
/// a dimmed backdrop, with a caption (role, dimensions, "i / n"), on-screen Close / Previous /
/// Next controls, and a focus trap. `None` when the viewer is closed, the album has no scan
/// model, or the index is out of range. Visualization only: the index math lives in
/// `app/src/scans.rs`, the open/close + prefetch in `app/src/main.rs`, decode in the
/// `app/src/media` module. Composited over the shell by `crate::view`.
pub(crate) fn overlay(s: &State, p: &Palette, scale: f32) -> Option<El> {
    let v = s.scans_viewer?;
    let model = s.scan_model(&v.album)?;
    let len = model.items.len();
    let item = model.items.get(v.cur)?;
    let host = s.host.clone();
    let app = s.app_handle.clone();
    let image = s
        .media
        .scan_image(item, v.album, &host, app, DisplaySize { px: 2048.0, scale })
        .full;

    // "Front \u{00b7} 3000\u{00d7}3000 \u{00b7} 1 / 5" (role, dims, position). The dimensions
    // segment is dropped when the scan reports no size (avif/heic 0x0), rather than show a
    // bare separator.
    let role = t!(role_key(item.role));
    let counter = t!("album.scans.counter", i => v.cur + 1, n => len);
    let caption = match item.dims {
        Some((w, h)) => format!("{role} \u{00b7} {w}\u{00d7}{h} \u{00b7} {counter}"),
        None => format!("{role} \u{00b7} {counter}"),
    };

    // The stage: the fitted texture, a broken-image icon (undecodable or a decode failure), or
    // the bare backdrop while a decodable scan is still being produced.
    let errored = image.as_ref().is_some_and(|img| img.error().is_some());
    let stage_inner = match cell_kind(image.is_some(), errored, item.format) {
        CellKind::Thumb => {
            let img = image.expect("a Thumb stage has a texture");
            let (tw, th) = img.pixels().size();
            let (ratio, cap_w, cap_h) = stage_caps(item.dims, tw, th, scale);
            el().key("scan-image")
                .aspect_fit(ratio)
                .max_w(cap_w)
                .max_h(cap_h)
                .pixels_fit(img.pixels(), SurfaceFit::Fit)
        }
        CellKind::Broken => icon(&icons::IMAGE_OFF, 64.0).color(p.text_secondary),
        CellKind::Decoding => el().key("scan-decoding"),
    };
    let stage = col()
        .key("scan-stage")
        .grow(1.0)
        .h_full()
        .min_h(0.0)
        .center()
        .child(stage_inner);

    let (first, last) = (v.cur == 0, v.cur + 1 >= len);
    let prev = nav_button(
        "scans.prev",
        &icons::CHEVRON_LEFT,
        !first,
        p,
        move |st: &mut State| {
            if let Some(vv) = st.scans_viewer.as_mut() {
                vv.cur = crate::scans::prev_index(vv.cur, len, false);
            }
            crate::prefetch_viewer(st);
        },
    );
    let next = nav_button(
        "scans.next",
        &icons::CHEVRON_RIGHT,
        !last,
        p,
        move |st: &mut State| {
            if let Some(vv) = st.scans_viewer.as_mut() {
                vv.cur = crate::scans::next_index(vv.cur, len, false);
            }
            crate::prefetch_viewer(st);
        },
    );
    let close = el()
        .key("scan-close")
        .size(36.0, 36.0)
        .center()
        .radius(radius::MD)
        .role("button")
        .label(t!("common.close").to_string())
        .focusable(true)
        .cursor(Cursor::Pointer)
        .hover(Color::WHITE.alpha(fx::HOVER))
        .press(Color::WHITE.alpha(fx::PRESS))
        .child(icon(&icons::X, 20.0).color(Color::WHITE))
        .on_press(|st: &mut State| crate::close_scans_viewer(st));

    Some(
        col()
            .key("scans-viewer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(Color::BLACK.alpha(0.85))
            .modal(true, crate::close_scans_viewer)
            .focus_group()
            // The viewer owns the arrows, Home/End and Escape on its own `on_key` (an ancestor
            // of its focused control), so they page the gallery and close the viewer AHEAD of
            // the focus group's own arrow traversal between the Prev/Next/Close buttons. The
            // shared `viewer_key` is the same logic `handle_key` runs when nothing here is
            // focused. Space/Enter (button activation) and every other key fall through.
            .on_key(|st: &mut State, ev, _tx| crate::viewer_key(st, &ev.key, ev.mods.ctrl))
            // A press on the dimmed backdrop (anything but a control) closes the viewer; the
            // controls are allowed modal members, so their own `on_press` fires instead. The
            // fullscreen backdrop has nothing truly "outside" it, so `.modal`'s click-outside
            // never fires here; this handler is what dismisses it.
            .on_press(|st: &mut State| crate::close_scans_viewer(st))
            .child(
                row()
                    .key("scans-viewer-bar")
                    .w_full()
                    .px(space::SECTION)
                    .py(space::MD)
                    .child(el().grow(1.0))
                    .child(close),
            )
            .child(
                row()
                    .key("scans-viewer-stage-row")
                    .grow(1.0)
                    .w_full()
                    .min_h(0.0)
                    .center_y()
                    .gap(space::MD)
                    .px(space::MD)
                    .child(prev)
                    .child(stage)
                    .child(next),
            )
            .child(
                row()
                    .key("scans-viewer-caption")
                    .w_full()
                    .center()
                    .py(space::MD)
                    .child(text(caption).font(type_::CAPTION).color(Color::WHITE)),
            ),
    )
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

    #[test]
    fn stage_caps_shape_a_wide_and_a_tall_scan_to_their_native_size() {
        // A very wide scan keeps a > 1 ratio; a very tall one a < 1 ratio. The caps are the
        // native pixels in points (pixels / scale), the ceiling that stops an upscale.
        let (ratio_w, cw, ch) = stage_caps(Some((3000, 1000)), 0, 0, 2.0);
        assert!((ratio_w - 3.0).abs() < 1e-3, "wide scan ratio is w/h");
        assert_eq!((cw, ch), (1500.0, 500.0), "caps are native pixels / scale");
        let (ratio_h, cw, ch) = stage_caps(Some((1000, 3000)), 0, 0, 2.0);
        assert!((ratio_h - 1.0 / 3.0).abs() < 1e-3, "tall scan ratio is w/h");
        assert_eq!((cw, ch), (500.0, 1500.0));
    }

    #[test]
    fn stage_caps_fall_back_to_the_texture_size_when_dimensions_are_unknown() {
        // avif/heic report 0x0 (dims None): shape and cap by the decoded texture instead.
        let (ratio, cw, ch) = stage_caps(None, 800, 400, 1.0);
        assert!((ratio - 2.0).abs() < 1e-3);
        assert_eq!((cw, ch), (800.0, 400.0));
        // A zero-sized recorded dim is also treated as unknown and uses the texture.
        let (_, cw, _) = stage_caps(Some((0, 0)), 640, 480, 1.0);
        assert_eq!(cw, 640.0);
    }

    #[test]
    fn stage_caps_guard_a_sub_unit_scale_against_a_divide_up() {
        // A degenerate scale never enlarges the cap past native (scale clamps to >= 1).
        let (_, cw, ch) = stage_caps(Some((200, 100)), 0, 0, 0.0);
        assert_eq!(
            (cw, ch),
            (200.0, 100.0),
            "cap is never bigger than native pixels"
        );
    }
}
