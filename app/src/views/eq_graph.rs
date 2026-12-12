//! The **parametric EQ response-curve graph**, an Ableton EQ Eight / FabFilter
//! Pro-Q style plot: a log-frequency × dB display of the combined EQ response,
//! with a draggable node per band. Dragging a node moves its **frequency** (x)
//! and **gain** (y); the **mouse wheel** over the graph widens/narrows the nearest
//! band's **Q** (curvature); **double-clicking** a node removes its band (or adds a
//! bell on an empty spot). Gain-less shapes (cuts / notch) have no gain to set, so
//! their vertical drag adjusts Q instead. A **shelf** node rides its half-gain
//! crossing (`gain/2`, where the RBJ curve actually sits at f0), not the plateau, so
//! the handle stays on the line.
//!
//! The curve, grid and fill are drawn with [`rune::Shape`] in fractional
//! coordinates; the nodes are absolutely-positioned handles on top. All pointer
//! gestures live on the graph container (whose `Drag`/`WheelEvent` coordinates are
//! in its own layout points), so the handles are purely visual.
#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::HashMap;

use rune::{
    Color, Cursor, Cx, Drag, El, LineCap, Phase, Shape, WheelEvent, canvas, col, el, row, text,
};
use soul_player_host::{
    Band, BandKind, FREQ_MAX, FREQ_MIN, GAIN_LIMIT_DB, Q_MAX, Q_MIN, band_magnitude_db,
    eq_magnitude_db,
};

use crate::theme::Palette;
use crate::ui::{radius, space, type_};
use crate::{
    State, add_eq_band, arm_dsp_card, dsp_card_armed, remove_eq_band, set_eq_band,
    set_eq_band_enabled, set_eq_band_q, unit_bands, unit_preamp,
};

/// Graph height, in points.
const GRAPH_H: f32 = 190.0;
/// Fallback graph width before the first layout commits.
const FALLBACK_W: f32 = 780.0;
/// dB half-span shown (the plot runs −`DB_SPAN`..+`DB_SPAN`).
const DB_SPAN: f32 = GAIN_LIMIT_DB;
/// Representative device rate for the drawn curve, its shape is near-identical at
/// 44.1/48 kHz; the real filtering uses the actual device rate.
const VIZ_FS: f32 = 48_000.0;
/// Node handle diameter, in points.
const NODE_D: f32 = 15.0;
/// How near (points) a press must land to a node to count as grabbing/cycling it.
const GRAB_PX: f32 = 20.0;
/// Curve resolution (polyline points across the frequency range). Dense enough to
/// catch sharp high-Q bell peaks; the memoized (see `memoized_curves`) samples are
/// then Catmull-Rom smoothed into a continuous line, so the plot never shows facets.
const CURVE_N: usize = 256;
/// Catmull-Rom sub-points per segment for the EQ curve and the spectrum outline. The
/// base samples are straight-segment facets a few device pixels apart at 2x scale,
/// visible as "steps"; spline-densifying removes them for pennies of arithmetic.
const CURVE_SUB: usize = 5;
const SPEC_SUB: usize = 6;
/// Spectrum-analyzer display range (dBFS): the top and bottom of the plot.
const SPEC_TOP_DB: f32 = -8.0;
const SPEC_BOT_DB: f32 = -72.0;
/// Geometric Q step per wheel notch (Shift = fine).
const Q_STEP: f32 = 1.15;
const Q_STEP_FINE: f32 = 1.05;
/// Frequency axis LABELS along the bottom (the grid lines themselves are the full
/// 1-2-..-9 log decade grid, see `freq_grid_lines`).
const FREQ_TICKS: [(f32, &str); 6] = [
    (30.0, "30"),
    (100.0, "100"),
    (300.0, "300"),
    (1000.0, "1k"),
    (3000.0, "3k"),
    (10_000.0, "10k"),
];
/// dB axis LABELS up the left edge.
const DB_TICKS: [(f32, &str); 5] = [
    (12.0, "+12"),
    (6.0, "+6"),
    (0.0, "0"),
    (-6.0, "−6"),
    (-12.0, "−12"),
];

/// Fractional x (0..1) of a frequency on the log axis.
fn x_frac(f: f32) -> f32 {
    (f.ln() - FREQ_MIN.ln()) / (FREQ_MAX.ln() - FREQ_MIN.ln())
}

/// The frequency (Hz) at fractional x (the inverse of [`x_frac`]).
fn freq_at(xf: f32) -> f32 {
    FREQ_MIN * (FREQ_MAX / FREQ_MIN).powf(xf.clamp(0.0, 1.0))
}

/// The vertical log-frequency grid lines as `(freq_hz, is_major)`: the `1·10ⁿ` decade
/// lines are major (brighter), the `2..9·10ⁿ` lines minor, plus the 20 kHz edge, all
/// within the visible range. The classic EQ frequency grid, so a level reads at a
/// glance between the decade labels.
fn freq_grid_lines() -> impl Iterator<Item = (f32, bool)> {
    [10.0_f32, 100.0, 1000.0, 10_000.0]
        .into_iter()
        .flat_map(|decade| (1..10).map(move |m| (decade * m as f32, m == 1)))
        .filter(|&(f, _)| (FREQ_MIN..FREQ_MAX).contains(&f))
        .chain(std::iter::once((FREQ_MAX, true)))
}

/// Fractional y (0..1, top-down) of a dB value, `+DB_SPAN` at the top, 0 dB
/// centred, `−DB_SPAN` at the bottom.
fn y_frac(db: f32) -> f32 {
    (0.5 - db / (2.0 * DB_SPAN)).clamp(0.0, 1.0)
}

/// The gain (dB) at fractional y (the inverse of [`y_frac`]).
fn db_at(yf: f32) -> f32 {
    (0.5 - yf.clamp(0.0, 1.0)) * 2.0 * DB_SPAN
}

/// The Q at fractional y for a gain-less band: the top is narrow (`Q_MAX`), the
/// bottom wide (`Q_MIN`), on a log scale.
fn q_at(yf: f32) -> f32 {
    Q_MAX * (Q_MIN / Q_MAX).powf(yf.clamp(0.0, 1.0))
}

/// Whether a band is a shelf (low/high). A shelf's draggable handle rides its
/// half-gain crossing, not the plateau: the RBJ shelf the DSP crate implements
/// passes through `gain/2` dB at its corner frequency f0 (asserted in
/// `shelves_cross_half_their_gain_at_the_corner_frequency`), so drawing the node at
/// the plateau would float it off the curve and make the line appear to move at half
/// the drag speed, the "shelf acts weird" symptom.
fn is_shelf(kind: BandKind) -> bool {
    matches!(kind, BandKind::LowShelf | BandKind::HighShelf)
}

/// A node's fractional y: a shelf rides its half-gain crossing (`gain/2`, where its
/// curve actually sits at f0), a bell its peak (`gain`), a gain-less cut/notch the
/// centre line (its vertical drag sets Q instead).
fn node_yf(band: &Band) -> f32 {
    if is_shelf(band.kind) {
        y_frac(band.gain_db / 2.0)
    } else if band.kind.uses_gain() {
        y_frac(band.gain_db)
    } else {
        y_frac(0.0)
    }
}

/// The gain (dB) a vertical drag to fractional `yf` targets for a gain shape. A
/// shelf's handle tracks its half-gain crossing, so dragging it to `yf` puts the
/// plateau at `2×` that level (the handle stays under the cursor); a bell's handle is
/// its peak, so it maps 1:1. Both are clamped to the legal range by `clamp_band`.
fn drag_gain_db(kind: BandKind, yf: f32) -> f32 {
    if is_shelf(kind) {
        db_at(yf) * 2.0
    } else {
        db_at(yf)
    }
}

/// The index of the band whose node is nearest fractional x (0 when empty, callers
/// guard the empty case before indexing).
fn nearest_band(bands: &[Band], xf: f32) -> usize {
    (0..bands.len())
        .min_by(|&a, &b| {
            (x_frac(bands[a].freq) - xf)
                .abs()
                .total_cmp(&(x_frac(bands[b].freq) - xf).abs())
        })
        .unwrap_or(0)
}

/// A short human label for a filter shape.
fn kind_label(kind: BandKind) -> &'static str {
    match kind {
        BandKind::LowShelf => "Low shelf",
        BandKind::Peaking => "Bell",
        BandKind::HighShelf => "High shelf",
        BandKind::LowCut => "Low cut",
        BandKind::HighCut => "High cut",
        BandKind::Notch => "Notch",
    }
}

/// `"250 Hz"` / `"4.5 kHz"`.
fn fmt_hz(f: f32) -> String {
    if f >= 1000.0 {
        format!("{:.1} kHz", f / 1000.0)
    } else {
        format!("{f:.0} Hz")
    }
}

/// Fill the band between one contiguous curve `run` (all on a single side of the
/// baseline) and the `base` line, as a simple non-self-intersecting polygon.
fn fill_run_to_base(sh: Shape, run: &[[f32; 2]], base: f32, color: Color) -> Shape {
    if run.len() < 2 {
        return sh;
    }
    let mut poly = run.to_vec();
    poly.push([run[run.len() - 1][0], base]);
    poly.push([run[0][0], base]);
    sh.fill(poly, color)
}

/// Fractional y (top-down) of a spectrum dBFS level, mapped onto the plot's own
/// dBFS range (independent of the ±dB gain axis).
fn spec_yf(db: f32) -> f32 {
    ((SPEC_TOP_DB - db) / (SPEC_TOP_DB - SPEC_BOT_DB)).clamp(0.0, 1.0)
}

/// Draw the live spectrum behind the curve: the input (track) spectrum as a filled
/// area, and the output (input + EQ response) as an outline, so you see the
/// playing content *and* how the EQ reshapes it. Columns are log-spaced to match
/// the x-axis, so `col/(n-1)` is the fractional x directly.
fn draw_spectrum(mut sh: Shape, spectrum: &[f32], col_off: &[f32], p: &Palette) -> Shape {
    if spectrum.len() < 2 {
        return sh;
    }
    let span = (spectrum.len() - 1) as f32;
    // The analyzer only publishes ~96 columns; drawn as raw segments they read as blocky
    // steps, so smooth both outlines into continuous mountains.
    let input = smooth(
        &spectrum
            .iter()
            .enumerate()
            .map(|(i, &db)| [i as f32 / span, spec_yf(db)])
            .collect::<Vec<_>>(),
        SPEC_SUB,
    );
    // Input spectrum: filled grey mountains (the track's own content) down to the
    // baseline, with a defining outline.
    let mut area = input.clone();
    area.push([1.0, 1.0]);
    area.push([0.0, 1.0]);
    sh = sh.fill(area, p.text_secondary.alpha(0.42));
    sh = sh.stroke(input, 1.2, p.text_secondary.alpha(0.85));
    // Output spectrum (input + EQ response) as a brighter outline, the gap between it
    // and the input fill is the EQ's effect. The per-column EQ offset is precomputed
    // and memoized (it only moves when the bands do), so an animating spectrum just
    // adds a cached offset instead of redesigning every band's biquad each frame.
    let output = smooth(
        &spectrum
            .iter()
            .enumerate()
            .map(|(i, &db)| {
                [
                    i as f32 / span,
                    spec_yf(db + col_off.get(i).copied().unwrap_or(0.0)),
                ]
            })
            .collect::<Vec<_>>(),
        SPEC_SUB,
    );
    sh.stroke(output, 1.5, p.fg.alpha(0.5))
}

/// A response curve as fractional points, log-spaced across the range, from a
/// `freq -> dB` function.
fn curve_points(mag_db: impl Fn(f32) -> f32) -> Vec<[f32; 2]> {
    (0..=CURVE_N)
        .map(|i| {
            let t = i as f32 / CURVE_N as f32;
            let f = freq_at(t);
            [t, y_frac(mag_db(f))]
        })
        .collect()
}

/// Catmull-Rom-smooth a polyline into a denser one (`sub` points per input segment), so
/// the drawn line reads as a continuous curve instead of the visible straight facets
/// between samples (the "stepped" look at high display scale). Pure arithmetic, no
/// filter redesign, so it is cheap to run per frame. Endpoints are clamped, the curve
/// never extrapolates past its range.
fn smooth(pts: &[[f32; 2]], sub: usize) -> Vec<[f32; 2]> {
    if pts.len() < 3 || sub < 2 {
        return pts.to_vec();
    }
    let n = pts.len() as isize;
    let get = |i: isize| pts[i.clamp(0, n - 1) as usize];
    let mut out = Vec::with_capacity(pts.len() * sub);
    out.push(pts[0]);
    for i in 0..pts.len() - 1 {
        let (p0, p1, p2, p3) = (get(i as isize - 1), pts[i], pts[i + 1], get(i as isize + 2));
        for s in 1..=sub {
            let t = s as f32 / sub as f32;
            let (t2, t3) = (t * t, t * t * t);
            let cr = |a: f32, b: f32, c: f32, d: f32| {
                0.5 * (2.0 * b
                    + (-a + c) * t
                    + (2.0 * a - 5.0 * b + 4.0 * c - d) * t2
                    + (-a + 3.0 * b - 3.0 * c + d) * t3)
            };
            out.push([
                cr(p0[0], p1[0], p2[0], p3[0]),
                // Clamp the smoothed Y to the plot box. Catmull-Rom overshoots a sharp
                // knee, e.g. the live spectrum dropping to the display floor where a
                // track has no high-frequency content. An overshoot *below* the fill's
                // baseline (y = 1) makes the fill polygon self-intersect its own bottom
                // edge, and the tessellator flips the winding and paints a spurious
                // triangle fanning to the corner (the "weird triangle" bug). Keeping
                // every point inside [0,1] removes the crossing; the input is already in
                // range (both `spec_yf` and `y_frac` clamp), so only the interpolated
                // overshoot needs reining in.
                cr(p0[1], p1[1], p2[1], p3[1]).clamp(0.0, 1.0),
            ]);
        }
    }
    out
}

/// A per-unit memo of the expensive EQ-curve computation. The overall curve, the
/// selected band's isolated curve, and the per-spectrum-column EQ offsets all depend
/// only on the bands + preamp (+ selection), never on the live spectrum, so they are
/// cached by a fingerprint and reused every frame the spectrum animates behind a
/// static EQ, instead of redesigning every band's biquad at every sample point each
/// frame (the `coeffs` design runs `sin/cos/pow/sqrt`, so that was the hot spot).
#[derive(Default)]
struct CurveMemo {
    key: u64,
    curve: Vec<[f32; 2]>,
    sel_curve: Vec<[f32; 2]>,
    col_key: u64,
    col_len: usize,
    col_off: Vec<f32>,
}

thread_local! {
    static CURVE_MEMO: RefCell<HashMap<usize, CurveMemo>> = RefCell::new(HashMap::new());
}

/// Fold the bands + preamp (+ selection) into a change key: an equal key means the
/// drawn response is identical, so the cached curves may be reused. FNV-1a over the
/// raw bit patterns, so any parameter nudge (including a sign-only flip) changes it.
fn curve_key(bands: &[Band], preamp: f32, selected: Option<usize>) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |x: u32| {
        for byte in x.to_le_bytes() {
            h ^= u64::from(byte);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    for b in bands {
        mix(b.kind as u32);
        mix(b.freq.to_bits());
        mix(b.gain_db.to_bits());
        mix(b.q.to_bits());
        mix(u32::from(b.enabled));
    }
    mix(preamp.to_bits());
    mix(selected.map_or(u32::MAX, |i| i as u32));
    h
}

/// Fetch unit `unit`'s memoized curves, recomputing only when the EQ changed. Returns
/// the overall curve, the selected band's isolated curve (empty = nothing selected or
/// the band is bypassed), and the EQ offset (dB) at each spectrum column.
fn memoized_curves(
    unit: usize,
    bands: &[Band],
    preamp: f32,
    selected: Option<usize>,
    spectrum_len: usize,
) -> (Vec<[f32; 2]>, Vec<[f32; 2]>, Vec<f32>) {
    let key = curve_key(bands, preamp, selected);
    // The column offsets only shade the spectrum, so they ignore the selection.
    let col_key = curve_key(bands, preamp, None);
    CURVE_MEMO.with(|m| {
        let mut map = m.borrow_mut();
        let memo = map.entry(unit).or_default();
        if memo.key != key || memo.curve.is_empty() {
            memo.curve = curve_points(|f| eq_magnitude_db(bands, preamp, f, VIZ_FS));
            memo.sel_curve = match selected {
                Some(i) if bands.get(i).is_some_and(|b| b.enabled) => {
                    let band = bands[i];
                    curve_points(|f| band_magnitude_db(&band, f, VIZ_FS))
                }
                _ => Vec::new(),
            };
            memo.key = key;
        }
        if memo.col_key != col_key || memo.col_len != spectrum_len {
            memo.col_off = if spectrum_len >= 2 {
                let span = (spectrum_len - 1) as f32;
                (0..spectrum_len)
                    .map(|i| eq_magnitude_db(bands, preamp, freq_at(i as f32 / span), VIZ_FS))
                    .collect()
            } else {
                Vec::new()
            };
            memo.col_key = col_key;
            memo.col_len = spectrum_len;
        }
        (
            memo.curve.clone(),
            memo.sel_curve.clone(),
            memo.col_off.clone(),
        )
    })
}

/// The grid + live spectrum + 0 dB baseline + filled area + (selected band +
/// overall) response curves, in fractional [0,1]² coordinates. The `curve`,
/// `sel_curve` and `col_off` are precomputed + memoized by the caller so an
/// animating spectrum does not redesign the filters every frame.
fn graph_shape(
    curve: Vec<[f32; 2]>,
    sel_curve: Vec<[f32; 2]>,
    col_off: &[f32],
    spectrum: &[f32],
    p: &Palette,
) -> Shape {
    // Spline-smooth the sampled curves so the plot is a continuous line, not facets.
    let curve = smooth(&curve, CURVE_SUB);
    let sel_curve = smooth(&sel_curve, CURVE_SUB);
    let minor = p.border.alpha(0.22);
    let major = p.border.alpha(0.5);
    let base = y_frac(0.0);
    let mut sh = Shape::new().view_box(1.0, 1.0);
    // Horizontal dB grid: faint lines every 3 dB so a boost reads to the dB, the ±12
    // edges a touch brighter. The 0 dB baseline is drawn brightest below.
    for db in [-9.0, -6.0, -3.0, 3.0, 6.0, 9.0] {
        let y = y_frac(db);
        sh = sh.line([0.0, y], [1.0, y], 1.0, LineCap::Butt, minor);
    }
    for &db in &[-12.0, 12.0] {
        let y = y_frac(db);
        sh = sh.line([0.0, y], [1.0, y], 1.0, LineCap::Butt, major);
    }
    // Vertical log-frequency grid: the full 1-2-..-9 per decade (decades brighter), so
    // a frequency reads between the labels, like a hardware analyser.
    for (f, is_major) in freq_grid_lines() {
        let x = x_frac(f);
        sh = sh.line(
            [x, 0.0],
            [x, 1.0],
            1.0,
            LineCap::Butt,
            if is_major { major } else { minor },
        );
    }
    // The live spectrum, behind the EQ curve.
    sh = draw_spectrum(sh, spectrum, col_off, p);
    // Fill the band between the curve and the 0 dB baseline, split into contiguous
    // runs at each baseline crossing so boosts *and* cuts shade without the
    // self-intersection a single polygon would produce. Skipped when the spectrum
    // is showing, so the curve reads as a clean line over the mountains.
    if spectrum.len() < 2 {
        let fill = p.primary.alpha(0.14);
        let mut run: Vec<[f32; 2]> = Vec::new();
        for w in curve.windows(2) {
            let (a, b) = (w[0], w[1]);
            if run.is_empty() {
                run.push(a);
            }
            let (sa, sb) = (a[1] - base, b[1] - base);
            if (sa < 0.0 && sb > 0.0) || (sa > 0.0 && sb < 0.0) {
                let t = sa.abs() / (sa.abs() + sb.abs());
                let xc = a[0] + (b[0] - a[0]) * t;
                run.push([xc, base]);
                sh = fill_run_to_base(sh, &run, base, fill);
                run = vec![[xc, base], b];
            } else {
                run.push(b);
            }
        }
        sh = fill_run_to_base(sh, &run, base, fill);
    }
    // 0 dB baseline, brightest.
    sh = sh.line([0.0, base], [1.0, base], 1.0, LineCap::Butt, p.border);
    // The selected band's own (thin) response, so you see its shape in isolation.
    if !sel_curve.is_empty() {
        sh = sh.stroke(sel_curve, 1.0, p.accent.alpha(0.85));
    }
    // The overall curve, thick, on top.
    sh.stroke(curve, 2.0, p.primary)
}

/// A slim readout bar shown ABOVE unit `unit`'s graph (so it never covers the top
/// bands): the selected band's shape · frequency · gain · Q and a per-band bypass
/// toggle, or a hint when nothing in THIS unit is selected. Fixed height, so
/// selecting doesn't jump the layout.
fn readout_bar(unit: usize, s: &State, p: &Palette) -> El {
    let bar = row()
        .key(format!("eq-readout-{unit}"))
        .w_full()
        .h(20.0)
        .center_y()
        .gap(space::SM);
    let Some((u, i, band)) = s
        .eq_selected
        .filter(|(u, _)| *u == unit)
        .and_then(|(u, i)| unit_bands(s, u).get(i).map(|b| (u, i, *b)))
    else {
        return bar.child(
            // Grows + truncates so the hint never pushes past the card's right edge on a
            // phone-width pane (the bar is a fixed height, so it cannot wrap).
            text("Drag a node, or add a band, to shape the sound".to_string())
                .font(type_::CAPTION)
                .color(p.text_secondary)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        );
    };
    let txt = if band.kind.uses_gain() {
        format!(
            "{} · {} · {:+.1} dB · Q {:.2}",
            kind_label(band.kind),
            fmt_hz(band.freq),
            band.gain_db,
            band.q
        )
    } else {
        format!(
            "{} · {} · Q {:.2}",
            kind_label(band.kind),
            fmt_hz(band.freq),
            band.q
        )
    };
    let enabled = band.enabled;
    let chip = text(if enabled { "On" } else { "Bypassed" }.to_string())
        .font(type_::LABEL)
        .px(space::SM)
        .py(space::XXS)
        .radius(radius::SM)
        .key(format!("eq-band-bypass-{unit}"))
        .role("button")
        .focusable(true)
        .cursor(Cursor::Pointer)
        .on_press(move |st: &mut State| set_eq_band_enabled(st, u, i, !enabled));
    let chip = if enabled {
        chip.fill(p.primary.alpha(0.16)).color(p.primary)
    } else {
        chip.fill(p.muted).color(p.text_secondary)
    };
    // The summary grows + truncates (taking the spacer's old role), so a long shape ·
    // freq · gain · Q string gives way instead of shoving the bypass chip off the edge.
    bar.child(
        text(txt)
            .font(type_::CAPTION)
            .color(p.fg)
            .grow(1.0)
            .min_w(0.0)
            .truncate(),
    )
    .child(chip)
}

/// The response-curve graph: the `canvas`, axis labels, and a draggable handle per
/// band. All gestures live on the container; `cx` gives its laid-out size so the
/// handles sit on the curve.
pub(crate) fn eq_graph(unit: usize, s: &State, p: &Palette, cx: &Cx<State>) -> El {
    let graph_key = format!("eq-graph-{unit}");
    let [gw, gh] = cx.layout_size(&graph_key).unwrap_or([FALLBACK_W, GRAPH_H]);
    // This card's graph operates on unit `unit`; its gestures capture that index
    // (Copy) and pass it to the unit-indexed mutators.
    let bands = unit_bands(s, unit);
    let preamp = unit_preamp(s, unit);
    // The selected band index, but only when the selection belongs to this unit.
    let selected = s.eq_selected.and_then(|(u, i)| (u == unit).then_some(i));
    // Memoized so the curve is only recomputed when the EQ changes, not every frame the
    // live spectrum animates behind it.
    let (curve, sel_curve, col_off) =
        memoized_curves(unit, bands, preamp, selected, s.spectrum.len());
    let mut graph = col()
        .key(graph_key)
        .w_full()
        .h(GRAPH_H)
        .child(
            canvas(graph_shape(curve, sel_curve, &col_off, &s.spectrum, p))
                .w_full()
                .h_full(),
        )
        // Drag a handle: x = frequency, y = gain (or Q for a gain-less shape).
        // Double-click a handle removes its band; double-click an empty spot adds a
        // bell there. The nearest band to the press point is the one grabbed.
        .on_drag(move |st: &mut State, d: &mut Drag, _tx| {
            let xf = (d.x / gw.max(1.0)).clamp(0.0, 1.0);
            let yf = (d.y / gh.max(1.0)).clamp(0.0, 1.0);
            match d.phase {
                Phase::Down => {
                    // Clicking into the graph arms this card, so its node / number-box
                    // wheel gestures start adjusting values (see `dsp_card_armed`).
                    arm_dsp_card(st, unit);
                    // Is the press on an existing handle?
                    let grabbed = (!unit_bands(st, unit).is_empty()).then(|| {
                        let bands = unit_bands(st, unit);
                        let i = nearest_band(bands, xf);
                        let band = bands[i];
                        let dx = x_frac(band.freq) * gw - d.x;
                        let dy = node_yf(&band) * gh - d.y;
                        let near = (dx * dx + dy * dy).sqrt() <= GRAB_PX;
                        (i, band, near)
                    });
                    if d.clicks >= 2 {
                        // Double-click: remove the handle under the pointer, else add
                        // a bell at the cursor and start dragging it.
                        match grabbed {
                            Some((i, _, true)) => {
                                remove_eq_band(st, unit, i);
                                st.eq_drag = None;
                            }
                            _ => {
                                if let Some(i) = add_eq_band(st, unit, freq_at(xf), db_at(yf)) {
                                    let b = unit_bands(st, unit)[i];
                                    st.eq_drag = Some((unit, i, b));
                                }
                            }
                        }
                    } else if let Some((i, band, _)) = grabbed {
                        st.eq_selected = Some((unit, i));
                        st.eq_drag = Some((unit, i, band));
                    }
                }
                Phase::Move => {
                    if let Some((u, i, start)) = st.eq_drag {
                        let mut b = start;
                        b.freq = freq_at(xf);
                        if b.kind.uses_gain() {
                            b.gain_db = drag_gain_db(b.kind, yf);
                        } else {
                            b.q = q_at(yf);
                        }
                        set_eq_band(st, u, i, b);
                    }
                }
                Phase::Up => st.eq_drag = None,
            }
        })
        // Wheel over the graph adjusts the nearest band's Q (curvature); Shift fines
        // the step. Consume it so the settings page doesn't scroll. Windows delivers
        // Shift+wheel as a horizontal delta (`dx`, `dy == 0`), so read whichever axis
        // carries it or the fine step would always narrow one way.
        .on_wheel(move |st: &mut State, e: WheelEvent, _tx| {
            // Only an armed card's wheel adjusts Q; otherwise let it scroll the page, so
            // scrolling past the EQ never nudges a band by accident. Click the card first.
            if !dsp_card_armed(st, unit) || unit_bands(st, unit).is_empty() {
                return false;
            }
            let raw = if e.dy != 0.0 { e.dy } else { e.dx };
            if raw == 0.0 {
                return true;
            }
            let xf = (e.x / gw.max(1.0)).clamp(0.0, 1.0);
            let i = nearest_band(unit_bands(st, unit), xf);
            st.eq_selected = Some((unit, i));
            let step = if e.mods.shift { Q_STEP_FINE } else { Q_STEP };
            let factor = if raw < 0.0 { step } else { 1.0 / step };
            let q = unit_bands(st, unit)[i].q * factor;
            set_eq_band_q(st, unit, i, q);
            true
        });
    // Axis tick labels, under the nodes: frequency along the bottom, dB up the left.
    let tick = p.text_secondary.alpha(0.7);
    for (f, label) in FREQ_TICKS {
        graph = graph.child(
            el().absolute(x_frac(f) * gw + 3.0, gh - 16.0)
                .child(text(label).font(type_::CAPTION).color(tick)),
        );
    }
    for (db, label) in DB_TICKS {
        graph = graph.child(
            el().absolute(4.0, (y_frac(db) * gh - 7.0).max(1.0))
                .child(text(label).font(type_::CAPTION).color(tick)),
        );
    }
    // Band handles (visual only, the container owns the gestures).
    for (i, &band) in bands.iter().enumerate() {
        let is_selected = selected == Some(i);
        let node_x = x_frac(band.freq).clamp(0.0, 1.0) * gw - NODE_D / 2.0;
        let node_y = node_yf(&band) * gh - NODE_D / 2.0;
        let color = if !band.enabled {
            p.muted
        } else if is_selected {
            p.accent
        } else {
            p.primary
        };
        let node = el()
            .key(format!("eq-node-{unit}-{i}"))
            .absolute(node_x, node_y)
            .size(NODE_D, NODE_D)
            .radius(NODE_D / 2.0)
            .fill(color)
            // A ring in the page colour so the handle reads clearly over the curve.
            .border_sides([if is_selected { 2.5 } else { 2.0 }; 4], p.bg)
            .cursor(Cursor::Pointer);
        graph = graph.child(node);
    }
    // The readout sits ABOVE the plot so it never blocks the top bands.
    col()
        .key(format!("eq-graph-wrap-{unit}"))
        .w_full()
        .gap(space::XS)
        .child(readout_bar(unit, s, p))
        .child(graph)
}

#[cfg(test)]
mod tests {
    use super::*;
    use soul_player_host::default_bands;

    #[test]
    fn smoothing_keeps_the_curve_inside_the_plot_box() {
        // A sharp knee: mid-level content, then a hard drop to the bottom (y = 1). This
        // is what the live spectrum does when a track carries no high-frequency energy,
        // the top columns resting on the display floor. Catmull-Rom overshoots such a
        // knee; if the overshoot dips BELOW the fill's baseline (y = 1) the input-fill
        // polygon (curve + the [1,1]/[0,1] corners) self-intersects its own bottom edge,
        // and the tessellator flips the winding and paints a spurious triangle fanning
        // to the corner, the "weird triangle when the high end is 0" bug. Every smoothed
        // point must therefore stay inside the [0,1] plot box.
        let mut pts: Vec<[f32; 2]> = Vec::new();
        let n = 40usize;
        for i in 0..n {
            let x = i as f32 / (n - 1) as f32;
            pts.push([x, if x < 0.66 { 0.35 } else { 1.0 }]);
        }
        for sub in [SPEC_SUB, CURVE_SUB] {
            for p in smooth(&pts, sub) {
                assert!(
                    (0.0..=1.0).contains(&p[1]),
                    "smoothed point left the plot box (sub={sub}): {p:?}"
                );
            }
        }
    }

    #[test]
    fn frequency_axis_is_an_invertible_log_map() {
        assert!((x_frac(FREQ_MIN) - 0.0).abs() < 1e-6);
        assert!((x_frac(FREQ_MAX) - 1.0).abs() < 1e-6);
        // 1 kHz sits past centre on a 20..20k log axis.
        assert!(x_frac(1000.0) > 0.5 && x_frac(1000.0) < 0.6);
        // round-trips
        for &f in &[50.0, 440.0, 1000.0, 8000.0] {
            assert!((freq_at(x_frac(f)) - f).abs() < f * 1e-3);
        }
    }

    #[test]
    fn gain_axis_centres_zero_and_clamps() {
        assert!((y_frac(0.0) - 0.5).abs() < 1e-6);
        assert!((y_frac(DB_SPAN) - 0.0).abs() < 1e-6);
        assert!((y_frac(-DB_SPAN) - 1.0).abs() < 1e-6);
        assert_eq!(y_frac(DB_SPAN * 3.0), 0.0);
        // db_at inverts y_frac inside range
        assert!((db_at(y_frac(6.0)) - 6.0).abs() < 1e-3);
        assert!((db_at(y_frac(-9.0)) + 9.0).abs() < 1e-3);
    }

    #[test]
    fn q_maps_narrow_at_top_wide_at_bottom() {
        assert!((q_at(0.0) - Q_MAX).abs() < 1e-3);
        assert!((q_at(1.0) - Q_MIN).abs() < 1e-3);
        assert!(
            q_at(0.3) > q_at(0.7),
            "higher up the plot = narrower (bigger Q)"
        );
    }

    #[test]
    fn nearest_band_picks_the_closest_in_log_frequency() {
        let bands = default_bands();
        // default band 0 is the 80 Hz low shelf, band 7 the 15 kHz high shelf.
        assert_eq!(nearest_band(&bands, x_frac(85.0)), 0);
        assert_eq!(nearest_band(&bands, x_frac(14_000.0)), 7);
        // 2 kHz is band index 4 in the default layout.
        assert_eq!(nearest_band(&bands, x_frac(2000.0)), 4);
    }

    #[test]
    fn shelves_cross_half_their_gain_at_the_corner_frequency() {
        // The RBJ shelf (what the DSP crate implements) plateaus at the full gain but
        // passes through exactly gain/2 (dB) at its corner frequency f0, for every Q.
        // This is the standard the shelf handle rides on: the node sits at y_frac(g/2),
        // on the curve, not at the plateau. Verifying it here both answers "does the
        // shelf follow standards?" (yes) and backstops `node_yf`'s shelf branch.
        for &q in &[0.4_f32, 0.707, 1.5, 4.0] {
            for &g in &[6.0_f32, -8.0, 12.0] {
                for kind in [BandKind::LowShelf, BandKind::HighShelf] {
                    let b = Band {
                        kind,
                        freq: 200.0,
                        gain_db: g,
                        q,
                        enabled: true,
                    };
                    let at_f0 = band_magnitude_db(&b, 200.0, VIZ_FS);
                    assert!(
                        (at_f0 - g / 2.0).abs() < 0.25,
                        "{kind:?} Q{q} {g}dB: expected ~{} dB at f0, got {at_f0}",
                        g / 2.0
                    );
                }
            }
        }
    }

    #[test]
    fn shelf_node_rides_the_half_gain_point_not_the_plateau() {
        // A +12 dB low shelf's handle sits at gain/2 = +6 dB, which is where its curve
        // actually crosses f0, not at the +12 plateau (the old "floating node" bug).
        let shelf = Band {
            kind: BandKind::LowShelf,
            freq: 80.0,
            gain_db: 12.0,
            q: 0.7,
            enabled: true,
        };
        assert!(
            (node_yf(&shelf) - y_frac(6.0)).abs() < 1e-6,
            "shelf node should ride gain/2, not the plateau"
        );
        // And that y is on the drawn curve: node_yf ~= y_frac(curve at f0).
        let on_curve = y_frac(band_magnitude_db(&shelf, shelf.freq, VIZ_FS));
        assert!(
            (node_yf(&shelf) - on_curve).abs() < 0.02,
            "shelf node must sit on the curve at f0 ({} vs {on_curve})",
            node_yf(&shelf)
        );
        // A bell's handle stays at its peak gain (unchanged behaviour).
        let bell = Band {
            kind: BandKind::Peaking,
            freq: 1000.0,
            gain_db: 9.0,
            q: 1.0,
            enabled: true,
        };
        assert!((node_yf(&bell) - y_frac(9.0)).abs() < 1e-6);
    }

    #[test]
    fn dragging_a_shelf_targets_twice_the_handle_level() {
        // Dragging a shelf handle to +6 dB sets a +12 dB plateau (the handle rides the
        // half-gain point), while a bell maps 1:1.
        assert!((drag_gain_db(BandKind::LowShelf, y_frac(6.0)) - 12.0).abs() < 1e-3);
        assert!((drag_gain_db(BandKind::HighShelf, y_frac(-4.0)) + 8.0).abs() < 1e-3);
        assert!((drag_gain_db(BandKind::Peaking, y_frac(6.0)) - 6.0).abs() < 1e-3);
    }

    #[test]
    fn a_boosted_band_lifts_the_overall_curve_above_centre() {
        let mut bands = default_bands();
        bands[4].gain_db = GAIN_LIMIT_DB; // 2 kHz bell
        let curve = curve_points(|f| eq_magnitude_db(&bands, 0.0, f, VIZ_FS));
        let near_2k = curve
            .iter()
            .min_by(|a, b| {
                (a[0] - x_frac(2000.0))
                    .abs()
                    .total_cmp(&(b[0] - x_frac(2000.0)).abs())
            })
            .unwrap();
        assert!(near_2k[1] < 0.5, "a boost should sit above the centre line");
    }

    #[test]
    fn the_graph_wheel_adjusts_q_only_when_the_card_is_armed() {
        use rune::{Env, Runtime, WheelEvent};

        fn eqv(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            eq_graph(0, s, &p, cx)
        }

        let _locale = crate::config::use_test_locale("en");
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        // A known unit with the full default band set, so the test does not depend on
        // whatever chain the config happens to hold.
        s.dsp_units = vec![soul_player_host::DspUnit::Eq(
            soul_player_host::EqUnit::default(),
        )];
        s.dsp_expanded = vec![true];
        s.dsp_active = Some(0); // armed from the start
        let env = Env {
            system_dark: true,
            scale: 1.0,
        };
        let mut rt = Runtime::new(s, eqv, (780.0, 240.0), env);
        rt.frame(0.0);
        rt.frame(0.0);
        let (x, y) = rt.find("eq-graph-0").expect("the EQ graph renders");

        // Armed: the wheel over the graph adjusts the nearest band's Q.
        let before: Vec<f32> = unit_bands(&rt.state, 0).iter().map(|b| b.q).collect();
        assert!(!before.is_empty(), "the test unit has bands to adjust");
        rt.wheel_event(WheelEvent::new(0.0, -10.0).at(x, y));
        rt.frame(0.0);
        assert!(
            rt.state.eq_selected.is_some(),
            "the wheel reached the graph handler"
        );
        let armed: Vec<f32> = unit_bands(&rt.state, 0).iter().map(|b| b.q).collect();
        assert_ne!(
            before, armed,
            "an armed card's wheel widens/narrows the nearest band's Q"
        );

        // Disarm (as clicking outside would), then the same wheel is ignored, it falls
        // through to the page scroll so scrolling past the EQ changes nothing.
        rt.update(|st: &mut State, _tx: &mut rune::Tx| crate::disarm_dsp_card(st));
        rt.frame(0.0);
        rt.wheel_event(WheelEvent::new(0.0, -10.0).at(x, y));
        rt.frame(0.0);
        let disarmed: Vec<f32> = unit_bands(&rt.state, 0).iter().map(|b| b.q).collect();
        assert_eq!(armed, disarmed, "a disarmed card must ignore the wheel");
    }
}
