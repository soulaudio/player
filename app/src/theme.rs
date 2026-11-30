//! The old soul-player Day/Night palettes as Rune colors, selected by system theme.
#![forbid(unsafe_code)]

use rune::Color;
use serde::{Deserialize, Serialize};

// `rune::Color` is linear sRGB (`crates/rune/src/color.rs:1`: "Colour in linear
// sRGB with straight alpha"), not gamma-encoded 0-255/255.0 values: the naive
// `r as f32 / 255.0` conversion the brief sketched renders visibly washed-out
// (confirmed by snapshot) because it skips the sRGB->linear decode. Route
// through the crate's own `color::hex` parser instead, which does the decode
// (`srgb_decode`) the same way `examples/*` author colors from hex.

#[derive(Clone, Copy)]
pub struct Palette {
    pub bg: Color,
    pub fg: Color,
    pub card: Color,
    pub primary: Color,
    pub accent: Color,
    pub muted: Color,
    pub border: Color,
    pub text_secondary: Color,
    /// A remote source's online-health dot (Settings → Sources). The one
    /// semantic "good/connected" color in either palette, everything else
    /// here is a neutral/brand hue, but online/offline needs a color that
    /// reads as a status signal independent of the warm Day / cool Night hues.
    pub online: Color,
    /// "Some, but not all" status color, the title-bar remote-health
    /// indicator's partial state (a mix of online and offline remotes), and
    /// any future amber/caution reading. Independent of `accent` (Night's own
    /// accent happens to be amber-ish too, but for a brand hue, not a status).
    pub warning: Color,
    /// "Bad/unreachable" status color: the title-bar remote-health
    /// indicator's down state (every enabled remote offline). Paired with
    /// `online`/`warning` as the one semantic red in either palette.
    pub danger: Color,
    /// The Tracks table FORMAT badge's lossless accent (FLAC/WAV/AIFF/ALAC/WV):
    /// a blue/teal hue absent from the rest of the warm Day / cool Night brand
    /// palette, dedicated so the badge reads as a distinct codec-family signal
    /// (see `views::library::format_badge`), not the page's own primary/accent.
    pub format_lossless: Color,
    /// The Tracks table FORMAT badge's DSD accent (DSF/DFF): a purple/magenta
    /// hue distinct from both `format_lossless` and `primary` (Night's `primary`
    /// is lavender-adjacent, so this leans more magenta to stay distinguishable).
    pub format_dsd: Color,
}

pub(crate) fn hex(s: &str) -> Color {
    rune::color::hex(s).unwrap_or_else(|| panic!("invalid palette hex literal {s:?}"))
}

/// The 13 token field names, in `ColorsSpec` field order. The editor iterates
/// these for its per-token rows.
pub const TOKEN_NAMES: [&str; 13] = [
    "bg",
    "fg",
    "card",
    "primary",
    "accent",
    "muted",
    "border",
    "text_secondary",
    "online",
    "warning",
    "danger",
    "format_lossless",
    "format_dsd",
];

pub const CURRENT_THEME_VERSION: u32 = 1;

/// A theme as stored on disk and exchanged by import/export. Hex is the source
/// of truth; `Palette` is only the resolved render form.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ThemeSpec {
    #[serde(default = "default_theme_version")]
    pub version: u32,
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    pub dark: bool,
    pub colors: ColorsSpec,
}

fn default_theme_version() -> u32 {
    CURRENT_THEME_VERSION
}

/// The 13 palette tokens, each a `#rrggbb` string. Field names are the JSON keys.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ColorsSpec {
    pub bg: String,
    pub fg: String,
    pub card: String,
    pub primary: String,
    pub accent: String,
    pub muted: String,
    pub border: String,
    pub text_secondary: String,
    pub online: String,
    pub warning: String,
    pub danger: String,
    pub format_lossless: String,
    pub format_dsd: String,
}

impl From<&ThemeSpec> for Palette {
    fn from(s: &ThemeSpec) -> Palette {
        let c = &s.colors;
        Palette {
            bg: hex(&c.bg),
            fg: hex(&c.fg),
            card: hex(&c.card),
            primary: hex(&c.primary),
            accent: hex(&c.accent),
            muted: hex(&c.muted),
            border: hex(&c.border),
            text_secondary: hex(&c.text_secondary),
            online: hex(&c.online),
            warning: hex(&c.warning),
            danger: hex(&c.danger),
            format_lossless: hex(&c.format_lossless),
            format_dsd: hex(&c.format_dsd),
        }
    }
}

impl ColorsSpec {
    /// The hex string for token `i` (0..13, in `TOKEN_NAMES` order).
    pub fn get(&self, i: usize) -> &str {
        match i {
            0 => &self.bg,
            1 => &self.fg,
            2 => &self.card,
            3 => &self.primary,
            4 => &self.accent,
            5 => &self.muted,
            6 => &self.border,
            7 => &self.text_secondary,
            8 => &self.online,
            9 => &self.warning,
            10 => &self.danger,
            11 => &self.format_lossless,
            _ => &self.format_dsd,
        }
    }

    /// Overwrite token `i` (0..13, in `TOKEN_NAMES` order).
    pub fn set(&mut self, i: usize, v: String) {
        match i {
            0 => self.bg = v,
            1 => self.fg = v,
            2 => self.card = v,
            3 => self.primary = v,
            4 => self.accent = v,
            5 => self.muted = v,
            6 => self.border = v,
            7 => self.text_secondary = v,
            8 => self.online = v,
            9 => self.warning = v,
            10 => self.danger = v,
            11 => self.format_lossless = v,
            _ => self.format_dsd = v,
        }
    }
}

impl ThemeSpec {
    /// Build a `Palette` only if every colour parses. Unlike `From`, this never
    /// panics, so the editor can preview a draft whose fields are mid-edit.
    pub fn try_palette(&self) -> Option<Palette> {
        let c = &self.colors;
        let h = |s: &str| rune::color::hex(s);
        Some(Palette {
            bg: h(&c.bg)?,
            fg: h(&c.fg)?,
            card: h(&c.card)?,
            primary: h(&c.primary)?,
            accent: h(&c.accent)?,
            muted: h(&c.muted)?,
            border: h(&c.border)?,
            text_secondary: h(&c.text_secondary)?,
            online: h(&c.online)?,
            warning: h(&c.warning)?,
            danger: h(&c.danger)?,
            format_lossless: h(&c.format_lossless)?,
            format_dsd: h(&c.format_dsd)?,
        })
    }
}

// The built-in token literals, in this fixed order: bg, fg, card, primary,
// accent, muted, border, text_secondary, online, warning, danger,
// format_lossless, format_dsd. Shared by the alloc-free `day()`/`night()` (the
// per-render hot path) and the `*_spec()` builders (picker/export only).
const DAY: [&str; 13] = [
    "#fbfaf8", "#2c2621", "#f7f6f2", "#563c29", "#c07859", "#f0eeea", "#e5e1dc", "#6b6157",
    "#4f8a5b", "#b5811f", "#b23a32", "#3f7cab", "#8a4fa3",
];
const NIGHT: [&str; 13] = [
    "#110f1a", "#e9e9ed", "#1b1825", "#ac94db", "#dd9a3c", "#221f2d", "#2a2735", "#9a94ab",
    "#7fd99a", "#e3b655", "#e2726a", "#7fb8e8", "#c678dd",
];
/// Spruce (dark): deep forest greens, a fir-green primary, warm amber accent.
const SPRUCE: [&str; 13] = [
    "#0e1a13", "#e4ece5", "#16271c", "#5cb27f", "#d8a441", "#1c2e22", "#2b3e31", "#9db4a4",
    "#6bd48f", "#e0b44e", "#e0706a", "#5bc0c8", "#b48ad6",
];

fn palette_from(a: &[&str; 13]) -> Palette {
    Palette {
        bg: hex(a[0]),
        fg: hex(a[1]),
        card: hex(a[2]),
        primary: hex(a[3]),
        accent: hex(a[4]),
        muted: hex(a[5]),
        border: hex(a[6]),
        text_secondary: hex(a[7]),
        online: hex(a[8]),
        warning: hex(a[9]),
        danger: hex(a[10]),
        format_lossless: hex(a[11]),
        format_dsd: hex(a[12]),
    }
}

fn colors_from(a: &[&str; 13]) -> ColorsSpec {
    ColorsSpec {
        bg: a[0].into(),
        fg: a[1].into(),
        card: a[2].into(),
        primary: a[3].into(),
        accent: a[4].into(),
        muted: a[5].into(),
        border: a[6].into(),
        text_secondary: a[7].into(),
        online: a[8].into(),
        warning: a[9].into(),
        danger: a[10].into(),
        format_lossless: a[11].into(),
        format_dsd: a[12].into(),
    }
}

/// Day (light): cream bg, espresso primary, terracotta accent. Alloc-free.
pub fn day() -> Palette {
    palette_from(&DAY)
}

/// Night (dark): midnight bg, lavender primary, amber accent. Alloc-free.
pub fn night() -> Palette {
    palette_from(&NIGHT)
}

fn day_spec() -> ThemeSpec {
    ThemeSpec {
        version: CURRENT_THEME_VERSION,
        id: "day".into(),
        name: "Day".into(),
        author: None,
        dark: false,
        colors: colors_from(&DAY),
    }
}

fn night_spec() -> ThemeSpec {
    ThemeSpec {
        version: CURRENT_THEME_VERSION,
        id: "night".into(),
        name: "Night".into(),
        author: None,
        dark: true,
        colors: colors_from(&NIGHT),
    }
}

fn spruce_spec() -> ThemeSpec {
    ThemeSpec {
        version: CURRENT_THEME_VERSION,
        id: "spruce".into(),
        name: "Spruce".into(),
        author: None,
        dark: true,
        colors: colors_from(&SPRUCE),
    }
}

/// The built-in themes, in picker order.
pub fn builtin_specs() -> [ThemeSpec; 3] {
    [day_spec(), night_spec(), spruce_spec()]
}

/// The palette for the selected theme. `active` is `system` | a built-in id
/// (`day`/`night`/`spruce`) | a custom theme id. The built-in arms stay
/// alloc-free (this runs once per view render); only a custom id walks the list.
pub fn resolve_palette(active: &str, customs: &[ThemeSpec], system_dark: bool) -> Palette {
    match active {
        "day" => day(),
        "night" => night(),
        "spruce" => palette_from(&SPRUCE),
        "system" => {
            if system_dark {
                night()
            } else {
                day()
            }
        }
        id => customs
            .iter()
            .find(|s| s.id == id)
            .map(Palette::from)
            // A deleted theme still referenced: fall back to the system pair.
            .unwrap_or_else(|| if system_dark { night() } else { day() }),
    }
}

/// The resolved theme spec (its name/dark/colours), for the editor to duplicate
/// as the starting point of a new theme. Cold path (editor only).
pub fn resolve_spec(active: &str, customs: &[ThemeSpec], system_dark: bool) -> ThemeSpec {
    let system = || {
        if system_dark {
            night_spec()
        } else {
            day_spec()
        }
    };
    match active {
        "day" => day_spec(),
        "night" => night_spec(),
        "spruce" => spruce_spec(),
        "system" => system(),
        id => customs
            .iter()
            .find(|s| s.id == id)
            .cloned()
            .unwrap_or_else(system),
    }
}

/// Make a theme id from a display name: lowercase, non-alphanumerics to hyphens,
/// collapsed and trimmed. Empty or all-symbol names yield `"custom"`.
pub fn slug(name: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in name.trim().to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let s = out.trim_matches('-').to_string();
    if s.is_empty() { "custom".into() } else { s }
}

/// Ids reserved for the built-in selections; a custom theme cannot take one.
pub const RESERVED_IDS: [&str; 4] = ["system", "day", "night", "spruce"];

/// One problem with a theme spec, as structured data so the UI can render a
/// human, localized explanation (never a raw `"fg/bg"` token pair). The view
/// layer turns each of these into a sentence (see `settings::theme_issue_text`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ThemeIssue {
    /// A WCAG contrast pair (index into [`CONTRAST_PAIRS`]) is below AA.
    Contrast {
        pair: usize,
        ratio: f32,
        critical: bool,
    },
    /// Colour token `token` (index into [`TOKEN_NAMES`]) isn't a valid `#rrggbb`.
    BadColor { token: usize },
    /// The name reduces to a built-in's reserved id.
    ReservedName,
    /// The id isn't lowercase letters, digits, or hyphens.
    BadId,
    /// The name is blank.
    EmptyName,
    /// The theme's format version is newer than this build understands.
    VersionTooNew,
    /// An imported file wasn't valid JSON.
    NotJson,
    /// An imported file couldn't be read.
    Unreadable,
}

/// The outcome of validating a theme spec: hard `errors` block import/save,
/// `warnings` are advisory (low-contrast but still usable pairs).
#[derive(Clone, Debug, Default)]
pub struct ValidationResult {
    pub errors: Vec<ThemeIssue>,
    pub warnings: Vec<ThemeIssue>,
}

/// Parse a `#rrggbb` string to 8-bit sRGB. `None` if it is not exactly that.
pub fn parse_hex6(s: &str) -> Option<[u8; 3]> {
    let s = s.strip_prefix('#')?;
    if s.len() != 6 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some([
        u8::from_str_radix(&s[0..2], 16).ok()?,
        u8::from_str_radix(&s[2..4], 16).ok()?,
        u8::from_str_radix(&s[4..6], 16).ok()?,
    ])
}

fn relative_luminance(rgb: [u8; 3]) -> f32 {
    fn lin(c: u8) -> f32 {
        let c = c as f32 / 255.0;
        if c <= 0.03928 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * lin(rgb[0]) + 0.7152 * lin(rgb[1]) + 0.0722 * lin(rgb[2])
}

/// The WCAG 2.1 contrast ratio between two `#rrggbb` colours (1.0 to 21.0).
/// Returns 1.0 (worst) if either is unparseable, so a malformed pair never
/// reads as passing.
pub fn contrast(a: &str, b: &str) -> f32 {
    match (parse_hex6(a), parse_hex6(b)) {
        (Some(x), Some(y)) => {
            let (la, lb) = (relative_luminance(x), relative_luminance(y));
            let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
            (hi + 0.05) / (lo + 0.05)
        }
        _ => 1.0,
    }
}

/// Validate a spec for import or editor-save: structure (version, id, name,
/// 13 parseable hex colours) then WCAG contrast. Critical text/background pairs
/// below AA (4.5) are hard errors; softer pairs below AA are warnings only.
pub fn validate_spec(spec: &ThemeSpec) -> ValidationResult {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();

    if spec.version > CURRENT_THEME_VERSION {
        errors.push(ThemeIssue::VersionTooNew);
    }
    if RESERVED_IDS.contains(&spec.id.as_str()) {
        errors.push(ThemeIssue::ReservedName);
    } else if spec.id.is_empty()
        || !spec
            .id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        errors.push(ThemeIssue::BadId);
    }
    if spec.name.trim().is_empty() {
        errors.push(ThemeIssue::EmptyName);
    }

    let mut any_bad_color = false;
    for i in 0..TOKEN_NAMES.len() {
        if parse_hex6(spec.colors.get(i)).is_none() {
            errors.push(ThemeIssue::BadColor { token: i });
            any_bad_color = true;
        }
    }
    // Contrast only makes sense once every colour parses.
    if any_bad_color {
        return ValidationResult { errors, warnings };
    }

    // One source of truth for the pairs (shared with the picker's live readout):
    // a critical pair below AA breaks the theme (error); a soft pair only warns.
    for (pair, &(a, b, critical)) in CONTRAST_PAIRS.iter().enumerate() {
        let ratio = contrast(spec.colors.get(a), spec.colors.get(b));
        if ratio < AA_CONTRAST {
            let issue = ThemeIssue::Contrast {
                pair,
                ratio,
                critical,
            };
            if critical {
                errors.push(issue);
            } else {
                warnings.push(issue);
            }
        }
    }
    ValidationResult { errors, warnings }
}

/// The WCAG contrast pairs the editor surfaces live while picking a colour,
/// as `(a, b, critical)` token indices (into [`TOKEN_NAMES`]). Mirrors
/// [`validate_spec`]: the three critical text-on-surface pairs are hard (a theme
/// with one failing can't be saved), the rest advisory. Contrast is symmetric,
/// so the picker shows every pair the edited token appears in, from either side.
pub const CONTRAST_PAIRS: [(usize, usize, bool); 9] = [
    (1, 0, true),   // fg / bg
    (1, 2, true),   // fg / card
    (0, 3, true),   // bg / primary  (a primary button draws its label in bg)
    (7, 0, false),  // text_secondary / bg
    (7, 2, false),  // text_secondary / card
    (4, 0, false),  // accent / bg
    (8, 0, false),  // online / bg
    (9, 0, false),  // warning / bg
    (10, 0, false), // danger / bg
];

/// The contrast pairs that involve token `i`, for the picker's live readout.
/// Each entry is `(pair_index, ink_token, surface_token, critical)` in the pair's
/// own semantic order (ink over surface), so the view can look up the pair's human
/// description by `pair_index` regardless of which of the two the user is editing.
pub fn contrast_pairs_for(i: usize) -> Vec<(usize, usize, usize, bool)> {
    CONTRAST_PAIRS
        .iter()
        .enumerate()
        .filter(|(_, (a, b, _))| *a == i || *b == i)
        .map(|(pair, &(a, b, crit))| (pair, a, b, crit))
        .collect()
}

/// WCAG AA threshold for normal text. Below this a critical pair is an error
/// (blocks save); a soft pair is a warning.
pub const AA_CONTRAST: f32 = 4.5;
/// WCAG AA threshold for large text / UI components; between this and
/// [`AA_CONTRAST`] a pair is "borderline" rather than failing.
pub const AA_LARGE_CONTRAST: f32 = 3.0;

/// sRGB `[u8; 3]` to HSV: hue in `0..360`, saturation and value in `0..=1`.
/// Hue is 0 for any greyscale colour (the picker keeps its own hue across a
/// greyscale stop so the hue bar doesn't snap to red there).
pub fn rgb_to_hsv([r, g, b]: [u8; 3]) -> [f32; 3] {
    let (r, g, b) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let h = if d == 0.0 {
        0.0
    } else if max == r {
        60.0 * (((g - b) / d) % 6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    let h = if h < 0.0 { h + 360.0 } else { h };
    let s = if max == 0.0 { 0.0 } else { d / max };
    [h, s, max]
}

/// HSV (hue `0..360`, saturation/value `0..=1`) back to sRGB `[u8; 3]`.
pub fn hsv_to_rgb([h, s, v]: [f32; 3]) -> [u8; 3] {
    let h = h.rem_euclid(360.0);
    let s = s.clamp(0.0, 1.0);
    let v = v.clamp(0.0, 1.0);
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match (h / 60.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let to8 = |f: f32| ((f + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    [to8(r), to8(g), to8(b)]
}

/// sRGB `[u8; 3]` to a `#rrggbb` string.
pub fn rgb_to_hex([r, g, b]: [u8; 3]) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// HSV to a `#rrggbb` string (via [`hsv_to_rgb`]).
pub fn hsv_to_hex(hsv: [f32; 3]) -> String {
    rgb_to_hex(hsv_to_rgb(hsv))
}

/// A `#rrggbb` string to HSV, or `None` if it does not parse.
pub fn hex_to_hsv(hex: &str) -> Option<[f32; 3]> {
    parse_hex6(hex).map(rgb_to_hsv)
}

/// A sample custom spec for tests across this crate (starts from a built-in,
/// then overrides identity).
#[cfg(test)]
pub(crate) fn test_spec(id: &str, name: &str, dark: bool) -> ThemeSpec {
    let mut s = if dark { night_spec() } else { day_spec() };
    s.id = id.to_string();
    s.name = name.to_string();
    s.dark = dark;
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn custom(id: &str) -> ThemeSpec {
        let mut s = night_spec();
        s.id = id.into();
        s.name = format!("Custom {id}");
        s
    }

    #[test]
    fn builtins_are_day_night_spruce() {
        let specs = builtin_specs();
        let ids: Vec<_> = specs.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["day", "night", "spruce"]);
        assert!(!specs[0].dark && specs[1].dark && specs[2].dark);
        assert_eq!(specs[0].colors.bg, "#fbfaf8");
        // Every built-in id is reserved, so a custom theme cannot shadow it.
        for s in &specs {
            assert!(RESERVED_IDS.contains(&s.id.as_str()));
        }
    }

    #[test]
    fn resolve_selects_spruce_builtin() {
        assert_eq!(
            resolve_palette("spruce", &[], false).bg,
            palette_from(&SPRUCE).bg
        );
        assert_eq!(resolve_spec("spruce", &[], false).id, "spruce");
    }

    #[test]
    fn hsv_round_trips_through_rgb() {
        // Primaries, greys, and an arbitrary mid-tone survive rgb->hsv->rgb.
        for rgb in [
            [0, 0, 0],
            [255, 255, 255],
            [255, 0, 0],
            [0, 255, 0],
            [0, 0, 255],
            [128, 128, 128],
            [0xac, 0x94, 0xdb], // the night primary
            [0x5c, 0xb2, 0x7f], // the spruce primary
        ] {
            let back = hsv_to_rgb(rgb_to_hsv(rgb));
            // Allow a 1-step rounding wobble per channel.
            for ch in 0..3 {
                assert!(
                    (back[ch] as i16 - rgb[ch] as i16).abs() <= 1,
                    "round-trip {rgb:?} -> {back:?}"
                );
            }
        }
    }

    #[test]
    fn hsv_hex_helpers_agree() {
        assert_eq!(hsv_to_hex(rgb_to_hsv([255, 0, 0])), "#ff0000");
        assert_eq!(rgb_to_hex([0xac, 0x94, 0xdb]), "#ac94db");
        assert_eq!(hex_to_hsv("#000000").unwrap()[2], 0.0); // value 0 for black
        assert!(hex_to_hsv("nope").is_none());
    }

    #[test]
    fn hue_is_zero_for_greyscale_and_right_for_primaries() {
        assert_eq!(rgb_to_hsv([80, 80, 80])[1], 0.0); // saturation 0 -> grey
        assert!((rgb_to_hsv([255, 0, 0])[0] - 0.0).abs() < 0.5); // red ~0°
        assert!((rgb_to_hsv([0, 255, 0])[0] - 120.0).abs() < 0.5); // green ~120°
        assert!((rgb_to_hsv([0, 0, 255])[0] - 240.0).abs() < 0.5); // blue ~240°
    }

    #[test]
    fn contrast_pairs_find_pairs_involving_the_token() {
        // fg (1) participates in fg/bg (pair 0) and fg/card (pair 1), both critical;
        // the pair keeps its semantic (ink, surface) order regardless of edited token.
        let fg = contrast_pairs_for(1);
        assert!(
            fg.iter()
                .any(|&(p, a, b, c)| p == 0 && a == 1 && b == 0 && c)
        );
        assert!(
            fg.iter()
                .any(|&(p, a, b, c)| p == 1 && a == 1 && b == 2 && c)
        );
        // bg (0) appears both as ink (bg/primary) and as surface (fg/bg).
        let bg = contrast_pairs_for(0);
        assert!(bg.iter().any(|&(_, a, b, _)| a == 0 && b == 3)); // bg/primary
        assert!(bg.iter().any(|&(_, a, b, _)| a == 1 && b == 0)); // fg/bg (bg is surface)
        // border (6) is in no contrast pair.
        assert!(contrast_pairs_for(6).is_empty());
    }

    #[test]
    fn spec_json_round_trips() {
        let json = serde_json::to_string(&night_spec()).unwrap();
        let back: ThemeSpec = serde_json::from_str(&json).unwrap();
        assert_eq!(back.id, "night");
        assert!(back.dark);
        assert_eq!(back.colors.format_dsd, "#c678dd");
    }

    #[test]
    fn contrast_known_ratios() {
        // Black on white is the maximum 21:1; a colour on itself is 1:1.
        assert!((contrast("#000000", "#ffffff") - 21.0).abs() < 0.1);
        assert!((contrast("#777777", "#777777") - 1.0).abs() < 0.01);
        // Order independent.
        assert!((contrast("#ffffff", "#000000") - 21.0).abs() < 0.1);
    }

    #[test]
    fn builtin_palettes_pass_validation() {
        // Built-ins use reserved ids, so validate a non-reserved copy: this
        // asserts the Day/Night colours themselves are WCAG-clean (a user can
        // duplicate them without a contrast error).
        for mut spec in builtin_specs() {
            spec.id = format!("copy-{}", spec.id);
            let r = validate_spec(&spec);
            assert!(
                r.errors.is_empty(),
                "{} has errors: {:?}",
                spec.id,
                r.errors
            );
        }
    }

    #[test]
    fn validate_rejects_bad_hex_reserved_id_and_low_contrast() {
        // Bad hex on fg (token 1).
        let mut bad = test_spec("x", "X", true);
        bad.colors.fg = "nothex".into();
        assert!(
            validate_spec(&bad)
                .errors
                .iter()
                .any(|e| matches!(e, ThemeIssue::BadColor { token: 1 }))
        );

        // Reserved id.
        let reserved = test_spec("night", "Mine", true);
        assert!(
            validate_spec(&reserved)
                .errors
                .iter()
                .any(|e| matches!(e, ThemeIssue::ReservedName))
        );

        // Unreadable fg on bg: a critical-pair hard error (pair 0 = fg/bg).
        let mut low = test_spec("y", "Y", true);
        low.colors.bg = "#111111".into();
        low.colors.fg = "#131313".into();
        assert!(validate_spec(&low).errors.iter().any(|e| matches!(
            e,
            ThemeIssue::Contrast {
                pair: 0,
                critical: true,
                ..
            }
        )));
    }

    #[test]
    fn validate_warns_but_accepts_low_accent_contrast() {
        let mut s = test_spec("z", "Z", true);
        // Accent nearly matching bg: a warning (pair 5 = accent/bg), not an error.
        s.colors.accent = s.colors.bg.clone();
        let r = validate_spec(&s);
        assert!(r.errors.is_empty(), "accent contrast should not block");
        assert!(
            r.warnings
                .iter()
                .any(|w| matches!(w, ThemeIssue::Contrast { pair: 5, .. }))
        );
    }

    #[test]
    fn colors_get_set_round_trip_by_index() {
        let mut c = night_spec().colors;
        for (i, name) in TOKEN_NAMES.iter().enumerate() {
            let v = format!("#0000{:02x}", i);
            c.set(i, v.clone());
            assert_eq!(c.get(i), v, "token {name}");
        }
    }

    #[test]
    fn try_palette_is_none_on_bad_hex() {
        let good = night_spec();
        assert!(good.try_palette().is_some());
        let mut bad = night_spec();
        bad.colors.primary = "#nothex".into();
        assert!(bad.try_palette().is_none());
    }

    #[test]
    fn slug_makes_safe_ids() {
        assert_eq!(slug("Midnight Ocean"), "midnight-ocean");
        assert_eq!(slug("  Sunset  2000!! "), "sunset-2000");
        assert_eq!(slug("A/B\\C"), "a-b-c");
        assert_eq!(slug("!!!"), "custom");
        assert_eq!(slug(""), "custom");
        // Every slug is a legal custom id.
        for name in ["Midnight Ocean", "A/B\\C", "!!!", ""] {
            let s = slug(name);
            assert!(!RESERVED_IDS.contains(&s.as_str()));
            assert!(
                s.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            );
        }
    }

    #[test]
    fn resolve_spec_returns_the_selected_spec() {
        let customs = vec![test_spec("ocean", "Ocean", true)];
        assert_eq!(resolve_spec("day", &customs, true).id, "day");
        assert_eq!(resolve_spec("system", &customs, true).id, "night");
        assert_eq!(resolve_spec("ocean", &customs, false).name, "Ocean");
    }

    #[test]
    fn resolve_palette_selects_system_builtin_and_custom() {
        // A custom whose bg differs from both built-ins, so a match is unambiguous.
        let mut ocean = custom("ocean");
        ocean.colors.bg = "#010203".into();
        let customs = vec![ocean];
        let ocean_bg = Palette::from(&customs[0]).bg;
        assert_eq!(resolve_palette("system", &customs, true).bg, night().bg);
        assert_eq!(resolve_palette("system", &customs, false).bg, day().bg);
        assert_eq!(resolve_palette("day", &customs, true).bg, day().bg);
        assert_eq!(resolve_palette("night", &customs, false).bg, night().bg);
        assert_eq!(resolve_palette("ocean", &customs, false).bg, ocean_bg);
        // Unknown id falls back to the system pair.
        assert_eq!(resolve_palette("gone", &customs, true).bg, night().bg);
    }
}
