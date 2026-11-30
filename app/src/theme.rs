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

/// The built-in themes, in picker order.
pub fn builtin_specs() -> [ThemeSpec; 2] {
    [day_spec(), night_spec()]
}

/// The built-in spec for `"day"`/`"night"`, if `id` names one.
pub fn spec_for_builtin(id: &str) -> Option<ThemeSpec> {
    builtin_specs().into_iter().find(|s| s.id == id)
}

// Which theme an `active` string resolves to, given the custom list and the OS
// dark flag. One decision point behind both `resolve_palette` (hot, no clone)
// and `resolve_spec` (cold, for the picker/editor).
enum Resolved<'a> {
    Day,
    Night,
    Custom(&'a ThemeSpec),
}

fn resolve<'a>(active: &str, customs: &'a [ThemeSpec], system_dark: bool) -> Resolved<'a> {
    let system = |dark: bool| if dark { Resolved::Night } else { Resolved::Day };
    match active {
        "day" => Resolved::Day,
        "night" => Resolved::Night,
        "system" => system(system_dark),
        id => match customs.iter().find(|s| s.id == id) {
            Some(s) => Resolved::Custom(s),
            // A deleted theme still referenced: fall back to the system pair.
            None => system(system_dark),
        },
    }
}

/// The palette for the selected theme. `active` is `system` | `day` | `night` |
/// a custom theme id.
pub fn resolve_palette(active: &str, customs: &[ThemeSpec], system_dark: bool) -> Palette {
    match resolve(active, customs, system_dark) {
        Resolved::Day => day(),
        Resolved::Night => night(),
        Resolved::Custom(s) => Palette::from(s),
    }
}

/// The resolved theme spec (its name/dark/colors), for the picker and editor.
pub fn resolve_spec(active: &str, customs: &[ThemeSpec], system_dark: bool) -> ThemeSpec {
    match resolve(active, customs, system_dark) {
        Resolved::Day => day_spec(),
        Resolved::Night => night_spec(),
        Resolved::Custom(s) => s.clone(),
    }
}

/// The light/dark built-in by a boolean, for the two deliberate fixed-palette
/// render paths (`library` tag chips, `signal_path`).
pub fn palette(dark: bool) -> Palette {
    if dark { night() } else { day() }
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
    fn builtins_are_day_then_night() {
        let specs = builtin_specs();
        assert_eq!(specs[0].id, "day");
        assert_eq!(specs[1].id, "night");
        assert!(!specs[0].dark && specs[1].dark);
        assert_eq!(specs[0].colors.bg, "#fbfaf8");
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
    fn resolve_spec_selects_system_builtin_and_custom() {
        let customs = vec![custom("ocean")];
        assert_eq!(resolve_spec("system", &customs, true).id, "night");
        assert_eq!(resolve_spec("system", &customs, false).id, "day");
        assert_eq!(resolve_spec("day", &customs, true).id, "day");
        assert_eq!(resolve_spec("night", &customs, false).id, "night");
        assert_eq!(resolve_spec("ocean", &customs, false).id, "ocean");
        // Unknown id falls back to the system pair.
        assert_eq!(resolve_spec("gone", &customs, true).id, "night");
    }
}
