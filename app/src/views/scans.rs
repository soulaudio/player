//! Renders the album "Scans" gallery (a role-ordered, VIRTUALIZED thumbnail grid, Resp-E)
//! and its fullscreen [`overlay`] viewer from the pure `scans::ScanModel`. Visualization
//! only: ordering/counts live in `app/src/scans.rs`, decode/caching in the `app/src/media`
//! module, and the open/close, prefetch and keyboard driving (`viewer_key`) in
//! `app/src/main.rs`. The whole section (header, disc captions and every grid row) is ONE
//! `El::virtual_rows` list ([`section`]), so only the on-screen window of cells is ever
//! built; each BUILT cell asks `State.media` for its thumb (an off-screen cell schedules no
//! decode at all), and while that decodes the cell is a muted placeholder box, an
//! undecodable scan (an unsupported format or a decode failure) draws the broken-image
//! icon. Clicking a cell calls `open_scans_viewer`; [`overlay`] then draws the chosen scan
//! fit to the viewport over a dimmed modal backdrop, with Close / Previous / Next controls,
//! a caption, a focus trap and keyboard navigation.
#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::rc::Rc;

use rune::{
    Anim, Color, Cursor, Drag, El, GrowthSpec, Phase, SurfaceFit, Transition, WheelEvent, col, el,
    icon, row, text,
};
use soul_player_host::{ImageFormat, SideRole};

use crate::State;
use crate::media::DisplaySize;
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

/// Whether a scan's catalog `format` can NEVER decode, so the cell shows the broken icon now
/// rather than a decoding placeholder. Reproduces core `soul-audio-media::decode`'s Broken
/// classification (Avif/Heic, or an unknown/absent format); that predicate is `pub(crate)` inside
/// the pinned crate and not re-exported through the host, so it is mirrored here.
/// FOLLOWUP: expose core's `is_decodable` through `soul-player-host` and route this through it.
fn format_is_undecodable(format: Option<ImageFormat>) -> bool {
    matches!(format, Some(ImageFormat::Avif | ImageFormat::Heic) | None)
}

/// The cell state for a request outcome: `(a texture came back, that texture errored,
/// the scan's format)`. An errored or absent-but-undecodable scan is Broken; an absent
/// decodable scan is still Decoding (its worker has not landed yet). Pure.
fn cell_kind(has_image: bool, image_errored: bool, format: Option<ImageFormat>) -> CellKind {
    match (has_image, image_errored) {
        (true, false) => CellKind::Thumb,
        (true, true) => CellKind::Broken,
        (false, _) => {
            if format_is_undecodable(format) {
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
/// index space, Task 5), handed down by [`scan_row`] so no per-cell rescan is needed.
/// Only called for a cell the virtualized grid actually builds (Resp-E): an off-screen
/// scan schedules no decode at all, not even a cancelled one.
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
    // Decode at the cell's ACTUAL longest side, not the fixed `CELL` minimum: `grid::columns`
    // stretches `cell_w` past `CELL` to fill the row, and a tall booklet page makes `cell_h` up to
    // 3x `cell_w`, so requesting a flat `CELL` left every preview upscaling a 176pt thumb (blurry,
    // worst on tall scans). The bucketing folds nearby sizes together so a minor resize doesn't
    // re-decode, and core's DCT-scaled JPEG path keeps the larger thumb cheap.
    let frame = s.media.scan_image(
        item,
        model.album,
        DisplaySize {
            px: cell_w.max(cell_h),
            scale,
        },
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
        // The scans gallery has its own progressive path (ThumbHash placeholder below) and
        // non-square cells; folding it into image_el is a tracked follow-up.
        CellKind::Thumb => {
            let tex = image.expect("a Thumb cell has a texture");
            base.pixels_fit(tex.pixels(), SurfaceFit::Fit) // arch-allow: scans gallery
        }
        CellKind::Broken => base
            .center()
            .child(icon(&icons::IMAGE_OFF, (cell_w * 0.35).round()).color(p.text_secondary)),
        // Decoding: paint the blurred ThumbHash placeholder when one is cached (a revisit, where
        // the disk sidecar already produced it) so the cell fills instantly and refines to the
        // sharp thumb; fall back to the muted box when no placeholder exists yet.
        CellKind::Decoding => match placeholder {
            Some(ph) => base.pixels_fit(ph.pixels(), SurfaceFit::Fit), // arch-allow: scans gallery blur-up
            None => base,
        },
    }
}

/// One flattened virtual row of the Scans section: the counted eyebrow header, a disc
/// caption (multi-disc only, carrying that disc GROUP's own scan count for the
/// whole-album caption's plural), or a row of up to `cols` cells. A `Cells` row holds
/// each cell's ABSOLUTE position in the role-ordered `ScanModel::items` (the viewer's
/// own index space), not a row-local index, so opening any cell -- windowed or not --
/// still opens the right scan (Resp-E).
///
/// The whole section (header + every disc's caption + every grid row) is ONE
/// `El::virtual_rows` list over this model, so layout builds only the on-screen window
/// of rows, which is the ONLY reason [`cell`] -- and so `State::media::scan_image` -- is
/// ever called for an off-screen scan: before this, [`section`] built an `El` (and so
/// scheduled a decode) for every scan unconditionally on first paint, however many were
/// actually visible. Pure: the row math is unit-tested without a Rune runtime.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ScanRow {
    /// The counted eyebrow ("12 scans").
    Header,
    /// `(disc, that group's own scan count)`. Disc 0 = whole-album scans, captioned
    /// through the plural family; a real disc names itself ("Disc 1").
    Caption(u8, usize),
    /// Up to `cols` cells, each the ABSOLUTE position of its [`ScanItem`] in
    /// `ScanModel::items`.
    Cells(Vec<usize>),
}

/// Chunk `positions` (already in the model's display order) into [`ScanRow::Cells`] rows
/// of up to `cols` each, appended to `out`. `cols` is clamped to at least 1 so a
/// degenerate pane width can't divide by zero or chunk into nothing.
fn push_cell_rows(out: &mut Vec<ScanRow>, positions: &[usize], cols: usize) {
    for chunk in positions.chunks(cols.max(1)) {
        out.push(ScanRow::Cells(chunk.to_vec()));
    }
}

/// Flatten `model` into the virtual row list [`section`] windows: the header, then
/// either one flat run of cell rows (the common single-disc case, after Task D's dedup)
/// or, for a GENUINE multi-disc album, each disc's caption followed by its own cell
/// rows, in disc order (mirrors the old per-disc `group_by_disc` loop, just flattened
/// into rows instead of separate sibling grids). Pure so the row math is tested
/// headlessly; `cols` is the current column count ([`grid::columns`]).
fn flatten_rows(model: &ScanModel, cols: usize) -> Vec<ScanRow> {
    let mut rows = vec![ScanRow::Header];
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
            rows.push(ScanRow::Caption(disc, items.len()));
            let positions: Vec<usize> = items.iter().map(|it| pos[&it.index]).collect();
            push_cell_rows(&mut rows, &positions, cols);
        }
    } else {
        let positions: Vec<usize> = (0..model.items.len()).collect();
        push_cell_rows(&mut rows, &positions, cols);
    }
    rows
}

/// Build one [`ScanRow`]'s element: the counted eyebrow, a disc caption (nested under a
/// plain wrapper so its OWN `scans-disc-{disc}` key survives the virtual list's row
/// wrapper, which `El::virtual_rows` rekeys positionally), or a row of up to `cols`
/// cells at the shared `cell_w`.
fn scan_row(
    s: &State,
    p: &Palette,
    scale: f32,
    model: &ScanModel,
    row_data: &ScanRow,
    cell_w: f32,
) -> El {
    match row_data {
        ScanRow::Header => text(crate::plural::tn("album.scans", model.items.len()))
            .font(type_::SECTION)
            .color(p.text_secondary),
        ScanRow::Caption(disc, group_count) => {
            let caption = if *disc == 0 {
                // Disc 0 = whole-album scans (not tied to a disc): the generic count,
                // rendered through the plural family so "1 scan" is not "1 scans".
                crate::plural::tn("album.scans", *group_count)
            } else {
                t!("album.disc", n => *disc).to_string()
            };
            col().w_full().child(
                text(caption)
                    .key(format!("scans-disc-{disc}"))
                    .font(type_::SECTION)
                    .color(p.text_secondary),
            )
        }
        ScanRow::Cells(positions) => {
            let mut r = row().w_full().gap(space::GUTTER);
            for &pos in positions {
                r = r.child(cell(s, p, scale, model, &model.items[pos], pos, cell_w));
            }
            r
        }
    }
}

/// The album "Scans" section: a counted eyebrow over a VIRTUALIZED thumbnail grid
/// (Resp-E), split into per-disc captioned rows for a multi-disc album. An empty model
/// renders nothing (its caller only invokes this for `Some(model)`, but guard anyway).
///
/// The whole section -- header, captions and every grid row -- is ONE
/// `El::virtual_rows` list, so only the rows in (and just around) the album page's
/// scroll viewport are ever built: only a BUILT cell calls `State::media::scan_image`,
/// so an off-screen scan schedules no decode until it is scrolled near. Grid rows are a
/// VARIABLE height (`cell_w * aspect`, Task 4's clamp), unlike a browse grid's fixed
/// square card, so there is no single exact row stride to window by; `cell_w` (a
/// square-ish estimate) stands in for every row -- including the much shorter header
/// and caption text rows -- same as the Tracks list and the queue rail already accept
/// an estimated row height. Rows near the top (the header, and a multi-disc album's
/// first caption) measure and self-correct within the first frame or two; the hard
/// constraint is "first paint builds only the on-screen window", not "windowed rows
/// never jitter an estimate".
pub(crate) fn section(s: &State, p: &Palette, scale: f32, model: &Rc<ScanModel>) -> El {
    if model.items.is_empty() {
        return el().key("scans-empty");
    }
    let pane_w = s.content_pane_w();
    let (cols, cell_w) = grid::columns(pane_w, CELL, space::GUTTER);
    let rows: Rc<[ScanRow]> = flatten_rows(model, cols).into();
    let count = rows.len();
    let build_model = Rc::clone(model);
    let pal = *p;
    col()
        .key("scans-section")
        .w_full()
        .gap(space::GUTTER)
        .pt(space::SECTION)
        // Breathing room below the last grid row so it never butts against the window
        // bottom (the scroll viewport's own padding does not extend past the last child).
        .pb(space::SECTION)
        .growth(GrowthSpec::default())
        .virtual_rows(
            count,
            cell_w,
            // Purely positional (no per-row memo, content rebuilt fresh each commit): a
            // constant version lets a re-commit skip the per-row key call, O(window)
            // instead of O(scan count).
            move |_s: &State, r: usize| Cow::Owned(format!("scans-row-{r}")),
            move |st: &State, r: usize| scan_row(st, &pal, scale, &build_model, &rows[r], cell_w),
        )
        .virtual_rows_version(0u8)
}

/// A compact, NON-virtualized scans row for embedding OUTSIDE the album page (the Now
/// Playing right column): up to `max` of the album's scans as [`cell`]s wrapping at the
/// container width, each opening the fullscreen viewer. Unlike [`section`] this is not a
/// growth stack, so it can sit among siblings in a scroll (the section must be a scroll's
/// LAST child). Cells keep each scan's own aspect (`cell` derives the height), so the row
/// wraps like a contact sheet.
pub(crate) fn preview_strip(
    s: &State,
    p: &Palette,
    scale: f32,
    model: &ScanModel,
    cell_w: f32,
    max: usize,
) -> El {
    let mut strip = row()
        .key("np-scans-strip")
        .flex_wrap()
        .gaps(space::SM, space::SM);
    for (idx, item) in model.items.iter().take(max).enumerate() {
        strip = strip.child(cell(s, p, scale, model, item, idx, cell_w));
    }
    strip
}

/// One round viewer control (previous / next): a 44pt white hit target drawing `glyph`. Rendered
/// only when the move is possible; at the first / last scan the arrow is omitted entirely (a
/// spacer holds its place) rather than shown greyed, so there is no disabled state here.
fn nav_button(
    key: &'static str,
    glyph: &'static rune::Icon,
    on: impl Fn(&mut State) + 'static,
) -> El {
    el().key(key)
        .size(44.0, 44.0)
        .center()
        .radius(radius::MD)
        .role("button")
        .label(t!(key).to_string())
        .focusable(true)
        .cursor(Cursor::Pointer)
        // A subtle dark backing so the white glyph stays legible floating over a bright scan.
        .fill(Color::BLACK.alpha(0.35))
        .hover(Color::WHITE.alpha(fx::HOVER))
        .press(Color::WHITE.alpha(fx::PRESS))
        .on_press(on)
        .child(icon(glyph, 24.0).color(Color::WHITE))
}

/// The fullscreen scan viewer: the scan at `State::scans_viewer.cur` fit to the viewport over
/// a dimmed backdrop, with a caption (role, dimensions, "i / n"), on-screen Close / Previous /
/// Next controls, and a focus trap. `None` when the viewer is closed, the album has no scan
/// model, or the index is out of range. Visualization only: the index math lives in
/// `app/src/scans.rs`, the open/close + prefetch in `app/src/main.rs`, decode in the
/// `app/src/media` module. Composited over the shell by `crate::view`.
pub(crate) fn overlay(s: &State, p: &Palette, scale: f32, window: [f32; 2]) -> Option<El> {
    let v = s.scans_viewer?;
    let model = s.scan_model(&v.album)?;
    let len = model.items.len();
    // The stage fills the whole window, so its centre (where the centred scan sits) is the window
    // centre. The wheel anchors its zoom at the cursor's offset from this, captured into the
    // handler below; the keyboard anchors at the centre itself.
    let center = [window[0] * 0.5, window[1] * 0.5];
    let item = model.items.get(v.cur)?;
    // Progressive blur-up, structured EXACTLY like the shared `image_el` so the low-to-high switch
    // never blanks. The SHARP is the COLLAPSED `full` of the 2048 request (`resolved.or(lower_tier)`,
    // not `image_pair`'s binary high-tier-only): it shows the best tier decoded so far - the small
    // tier first, UPGRADING TO 2048 IN PLACE under its stable key. An in-place pixel swap means no
    // remount and no enter-fade on the upgrade, so the sharpen is instant and continuous. The earlier
    // `image_pair().0` was 2048-ONLY, so when the big tier landed it MOUNTED A FRESH element that
    // faded in from opacity 0; on that same frame `MediaCache::land` drops every bucket of the
    // request (it re-resolves on the next get), so the small floor could vanish for a frame and the
    // fresh sharp faded in over the bare black backdrop - the "disappears when switching low to high"
    // the viewer showed. The FLOOR (a small GET, requested BEFORE the sharp so the sharp's
    // `lower_tier` peek finds the freshly re-uploaded small tile on a `land` frame) stays opaque
    // UNDER the sharp as the belt-and-suspenders low-res stand-in for the first frames, and warm-hits
    // the grid thumbnail the user just clicked.
    let floor = s
        .media
        .scan_image(item, v.album, DisplaySize { px: 256.0, scale })
        .full;
    let sharp = s
        .media
        .scan_image(item, v.album, DisplaySize { px: 2048.0, scale })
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

    // The stage: the whole scan (its two tiers blurring up), a broken-image icon (undecodable or a
    // decode failure), or the bare backdrop while a decodable scan is still being produced.
    let sharp_ok = sharp.as_ref().filter(|i| i.error().is_none());
    let soft_ok = floor.as_ref().filter(|i| i.error().is_none());
    // The scan's aspect ratio: its recorded dimensions, else whichever tier has decoded.
    let ratio = item
        .dims
        .filter(|&(w, h)| w > 0 && h > 0)
        .map(|(w, h)| f32::from(w) / f32::from(h))
        .or_else(|| {
            sharp_ok.or(soft_ok).map(|i| {
                let (tw, th) = i.pixels().size();
                tw.max(1) as f32 / th.max(1) as f32
            })
        });
    let stage_inner = if let Some(ratio) = ratio {
        // CONTAIN that FILLS: the stage box is the WHOLE scan (`aspect_fit`), scaled as large as
        // fits with no native-size cap (even a small scan grows to fill), undistorted and never
        // cropped; its tier layers fill it. Zoom (scale about the centre) magnifies and pan
        // (offset) roams, both instant so the image tracks the wheel / drag with no spring lag.
        // Scaling does not clip to the parent, so the unscaled `scan-stage` trims the overflow.
        let mut stack = el()
            .key("scan-image")
            .aspect_fit(ratio)
            .scale(crate::clamp_scan_zoom(v.zoom))
            .scale_motion(Anim::INSTANT)
            .offset(v.pan[0], v.pan[1])
            .offset_motion(Anim::INSTANT);
        // FLOOR: the soft stand-in, opaque, NO transition, persisting unbroken UNDER the sharp
        // tier so no frame is ever blank between tiers.
        if let Some(soft) = soft_ok {
            stack = stack.child(
                el().key("scan-soft")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .pixels_fit(soft.pixels(), SurfaceFit::Fit), // arch-allow: scans viewer (blur-up floor)
            );
        }
        // SHARP: the best tier decoded so far (the small tier first, upgrading to 2048 IN PLACE
        // under this stable key). An ENTER-ONLY opacity transition dissolves it in over the floor
        // the FIRST frame it appears; the later low-to-high upgrade is a keyed pixel swap, so it
        // sharpens instantly with no re-mount, no re-fade, and no fade OUT to the backdrop.
        if let Some(sharp) = sharp_ok {
            stack = stack.child(
                el().key("scan-sharp")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .pixels_fit(sharp.pixels(), SurfaceFit::Fit) // arch-allow: scans viewer (blur-up sharp)
                    .transition(Transition::asymmetric(
                        Transition::opacity(),
                        Transition::none(),
                    )),
            );
        }
        stack
    } else if sharp.as_ref().is_some_and(|i| i.error().is_some())
        || format_is_undecodable(item.format)
    {
        icon(&icons::IMAGE_OFF, 64.0).color(p.text_secondary)
    } else {
        el().key("scan-decoding")
    };
    // The fitted image, centred and FULL-BLEED: `pin` fills the whole stage (window) and
    // `center` centres the scan in it, so at fit the image uses the entire window (letterboxed,
    // never cropped) and a zoom scales it past the edges, clipped only by the window. No press
    // handler here, so a tap falls through to the stage's own gestures below.
    let stage_image = el()
        .key("scan-image-wrap")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .center()
        .child(stage_inner);

    let (first, last) = (v.cur == 0, v.cur + 1 >= len);
    // No left arrow on the first scan, no right arrow on the last (hidden, not greyed). A fixed
    // 44pt spacer holds the slot so the layout does not jump as the page changes. Paging resets
    // zoom + pan to the open zoom, like the keyboard (`viewer_key`).
    let prev = if first {
        el().key("scans-prev-spacer").size(44.0, 44.0)
    } else {
        nav_button("scans.prev", &icons::CHEVRON_LEFT, move |st: &mut State| {
            if let Some(vv) = st.scans_viewer.as_mut() {
                vv.cur = crate::scans::prev_index(vv.cur, len, false);
                vv.zoom = crate::SCAN_ZOOM_DEFAULT;
                vv.pan = [0.0, 0.0];
            }
            crate::prefetch_viewer(st);
        })
    };
    let next = if last {
        el().key("scans-next-spacer").size(44.0, 44.0)
    } else {
        nav_button(
            "scans.next",
            &icons::CHEVRON_RIGHT,
            move |st: &mut State| {
                if let Some(vv) = st.scans_viewer.as_mut() {
                    vv.cur = crate::scans::next_index(vv.cur, len, false);
                    vv.zoom = crate::SCAN_ZOOM_DEFAULT;
                    vv.pan = [0.0, 0.0];
                }
                crate::prefetch_viewer(st);
            },
        )
    };
    let close = el()
        .key("scan-close")
        .size(36.0, 36.0)
        .center()
        .radius(radius::MD)
        .role("button")
        .label(t!("common.close").to_string())
        .focusable(true)
        .cursor(Cursor::Pointer)
        // A dark backing so the X stays legible over a bright scan (matches the nav arrows).
        .fill(Color::BLACK.alpha(0.35))
        .hover(Color::WHITE.alpha(fx::HOVER))
        .press(Color::WHITE.alpha(fx::PRESS))
        .child(icon(&icons::X, 20.0).color(Color::WHITE))
        .on_press(|st: &mut State| crate::close_scans_viewer(st));

    // Top scrim + Close, pinned to the top edge over the full width. The Close sits BELOW the
    // title-bar band (`titlebar::HEIGHT`): the viewer covers the window from y=0, but the
    // window's caption buttons are drawn in that band on top and take the press first, so a
    // Close flush in the corner is unreachable under the OS close button. The gradient keeps the
    // glyph legible over a bright scan; the band carries no press handler, so a tap on it still
    // falls through to the stage (close).
    let top_bar = el()
        .key("scan-top-scrim")
        .pin(Some(0.0), Some(0.0), Some(0.0), None)
        .gradient(Color::BLACK.alpha(0.5), Color::TRANSPARENT)
        .px(space::SECTION)
        .pt(crate::views::titlebar::HEIGHT)
        .pb(space::LG)
        .child(row().w_full().child(el().grow(1.0)).child(close));

    // Prev / Next, pinned to the left / right edge and vertically centred, floating over the
    // image. On the first / last scan the slot holds the invisible spacer, so that edge is bare
    // image (and still closes on a tap).
    let left_slot = el()
        .key("scan-left-slot")
        .pin(Some(space::MD), Some(0.0), None, Some(0.0))
        .center_y()
        .child(prev);
    let right_slot = el()
        .key("scan-right-slot")
        .pin(None, Some(0.0), Some(space::MD), Some(0.0))
        .center_y()
        .child(next);

    // Bottom scrim + caption, pinned to the bottom edge over the full width. Same legibility
    // gradient as the top; no press handler, so a tap falls through to the stage.
    let bottom_bar = el()
        .key("scan-bottom-scrim")
        .pin(Some(0.0), None, Some(0.0), Some(0.0))
        .gradient(Color::TRANSPARENT, Color::BLACK.alpha(0.5))
        .pt(space::LG)
        .pb(space::MD)
        .child(
            row()
                .w_full()
                .center()
                .child(text(caption).font(type_::CAPTION).color(Color::WHITE)),
        );

    // The STAGE fills the whole window: the centred full-bleed image, pan/zoom, and a
    // tap-to-close backdrop, with the controls floating ON TOP (pinned children, painted after
    // the image). Because only the buttons carry a press handler, a tap anywhere else (image,
    // dim letterbox margins, scrims) reaches the stage.
    let stage = el()
        .key("scan-stage")
        .grow(1.0)
        .w_full()
        .min_h(0.0)
        // Clip the zoomed image to the window (scaling does not clip to the parent on its own)
        // and host the zoom (wheel) + pan (drag) gestures.
        .clip_soft(0.0)
        // A tap that is not on a control dismisses the viewer (the image, the dim letterbox
        // margins, the scrims). A drag still pans (it is not a tap); while zoomed IN a tap is
        // part of inspecting, so only an un-zoomed tap closes.
        .on_background_press(|st: &mut State| {
            if st.scans_viewer.is_some_and(|v| v.zoom <= 1.0) {
                crate::close_scans_viewer(st);
            }
        })
        .on_wheel(move |st: &mut State, e: WheelEvent, _tx| {
            if let Some(vv) = st.scans_viewer.as_mut() {
                // Wheel up (dy > 0, the app's scroll-up convention) zooms IN. A notched wheel
                // steps a fixed factor; a trackpad's precise deltas zoom proportionally.
                let factor = if e.precise {
                    (1.0 + e.dy * 0.01).clamp(0.5, 2.0)
                } else if e.dy > 0.0 {
                    crate::SCAN_ZOOM_STEP
                } else if e.dy < 0.0 {
                    1.0 / crate::SCAN_ZOOM_STEP
                } else {
                    1.0
                };
                let old = vv.zoom;
                vv.zoom = crate::clamp_scan_zoom(vv.zoom * factor);
                // Zoom ABOUT THE CURSOR: `e.x`/`e.y` are the pointer in the stage's own layout
                // points (the stage fills the window), so its offset from the window centre is the
                // anchor to hold fixed as the zoom changes. `scan_zoom_pan` adjusts the pan so the
                // content under the pointer stays put; without it, zooming drifts the view.
                let anchor = [e.x - center[0], e.y - center[1]];
                vv.pan = crate::scan_zoom_pan(vv.pan, old, vv.zoom, anchor);
                if vv.zoom <= 1.0 {
                    vv.pan = [0.0, 0.0];
                }
            }
            true
        })
        .on_drag(|st: &mut State, d: &mut Drag, _tx| {
            // Pan only while zoomed in; free pan (no clamp) for v1. `scans_pan_start` snapshots the
            // pan at press so each `Move` is that plus the gesture's cumulative travel.
            if !st.scans_viewer.is_some_and(|vv| vv.zoom > 1.0) {
                return;
            }
            match d.phase {
                Phase::Down => {
                    st.scans_pan_start = st.scans_viewer.map_or([0.0, 0.0], |vv| vv.pan);
                }
                Phase::Move => {
                    let start = st.scans_pan_start;
                    if let Some(vv) = st.scans_viewer.as_mut() {
                        vv.pan = [start[0] + d.dx, start[1] + d.dy];
                    }
                }
                Phase::Up => {}
            }
        })
        .child(stage_image)
        .child(top_bar)
        .child(left_slot)
        .child(right_slot)
        .child(bottom_bar);

    Some(
        col()
            .key("scans-viewer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            // The dim backdrop, shown only in the letterbox margins the image does not cover.
            .fill(Color::BLACK.alpha(0.85))
            .modal(true, crate::close_scans_viewer)
            .focus_group()
            // The viewer owns the arrows, Home/End and Escape on its own `on_key` (an ancestor
            // of its focused control), so they page the gallery and close the viewer AHEAD of
            // the focus group's own arrow traversal between the Prev/Next/Close buttons. The
            // shared `viewer_key` is the same logic `handle_key` runs when nothing here is
            // focused. Space/Enter (button activation) and every other key fall through.
            .on_key(|st: &mut State, ev, _tx| crate::viewer_key(st, &ev.key, ev.mods.ctrl))
            // The full-window stage fills the viewer and carries the backdrop tap-to-close and
            // the pan/zoom gestures; the controls float over it as its pinned children.
            .child(stage),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal `ScanItem` fixture: only `index` and `disc` matter to [`flatten_rows`]
    /// (it never reads format/dims/name for the row math).
    fn item(index: u32, disc: u8) -> ScanItem {
        ScanItem {
            index,
            role: SideRole::Booklet,
            disc,
            format: None,
            dims: None,
            name: String::new(),
            content_key: 0,
            size: 0,
            mtime_s: 0,
        }
    }

    fn model(items: Vec<ScanItem>, multi_disc: bool) -> ScanModel {
        ScanModel {
            album: soul_player_host::AlbumUidRef {
                source_uid: 0,
                album_uid: 0,
            },
            items,
            multi_disc,
        }
    }

    #[test]
    fn flatten_rows_chunks_a_single_disc_album_into_a_header_then_cell_rows() {
        let m = model((0..10).map(|i| item(i, 0)).collect(), false);
        let rows = flatten_rows(&m, 4);
        assert_eq!(rows.len(), 4, "header + ceil(10/4)=3 cell rows");
        assert_eq!(rows[0], ScanRow::Header);
        assert_eq!(rows[1], ScanRow::Cells(vec![0, 1, 2, 3]));
        assert_eq!(rows[2], ScanRow::Cells(vec![4, 5, 6, 7]));
        assert_eq!(
            rows[3],
            ScanRow::Cells(vec![8, 9]),
            "the last row is a short partial chunk, not padded or dropped"
        );
    }

    #[test]
    fn flatten_rows_interleaves_disc_captions_with_their_own_cell_rows_in_disc_order() {
        // A shuffled item order (not disc-ascending), so the function's own disc-ascending
        // GROUPING (not mere insertion order) is what is under test. Positions below are each
        // item's index INTO THIS VEC (the viewer's own index space): item(10,1) sits at
        // position 0, item(0,0) at position 1, item(11,1) at position 2, and so on.
        let items = vec![
            item(10, 1),
            item(0, 0),
            item(11, 1),
            item(20, 2),
            item(21, 2),
        ];
        let m = model(items, true);
        let rows = flatten_rows(&m, 10); // wide enough: one cell row per disc group
        assert_eq!(
            rows,
            vec![
                ScanRow::Header,
                ScanRow::Caption(0, 1),
                ScanRow::Cells(vec![1]), // disc 0's one item, at its model position
                ScanRow::Caption(1, 2),
                ScanRow::Cells(vec![0, 2]), // disc 1's two items, in ASCENDING position order
                ScanRow::Caption(2, 2),
                ScanRow::Cells(vec![3, 4]),
            ],
            "captions and their own cells interleave in disc order (0, 1, 2), each cell row \
             carrying ABSOLUTE positions into the model"
        );
    }

    #[test]
    fn flatten_rows_clamps_a_degenerate_zero_column_count_to_one_cell_per_row() {
        let m = model((0..3).map(|i| item(i, 0)).collect(), false);
        let rows = flatten_rows(&m, 0);
        assert_eq!(
            rows,
            vec![
                ScanRow::Header,
                ScanRow::Cells(vec![0]),
                ScanRow::Cells(vec![1]),
                ScanRow::Cells(vec![2]),
            ],
            "cols=0 never panics or chunks to nothing; it clamps to 1 cell per row"
        );
    }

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
