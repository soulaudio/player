//! Layout design tokens: the one place for spacing, corner radius, and type
//! sizes, so views read `space::SM` / `radius::MD` / `type_::TITLE` instead of
//! scattered magic numbers (the "primitive + semantic" token tiers every design
//! system converges on).
//!
//! Values are logical points and match the original Soul Audio Player's Tailwind scale,
//! a 4 pt grid whose common rungs land on 8, plus the 1.5/2.5 half-steps
//! (`SNUG` = 6, `COZY` = 10) the design actually uses, so adopting them is a
//! rename with no pixel drift, not a redesign.
//!
//! These tokens are theme-INVARIANT: only colour swaps between light and dark
//! (see [`crate::theme::Palette`]); spacing, radius, and type never do. The one
//! axis that *would* rescale spacing is display density (compact/comfortable);
//! that is deliberately deferred, see `.claude/skills/rune-layout`.
//!
//! Built on `rune::tok` (which ships a sparse `space`/`radius`/`type_` base);
//! this completes and names it for the app.
#![allow(dead_code)] // a complete scale, not every rung has a caller yet

/// Spacing (gaps and padding), in logical points. The base unit is `SM` (8);
/// `SNUG` (6) and `COZY` (10) are the Tailwind 1.5 / 2.5 half-steps the design
/// uses between the main rungs. Prefer `gap` on the parent over per-child margin
/// (see the rune-layout skill), and the semantic aliases below where they fit.
pub mod space {
    pub const NONE: f32 = 0.0;
    /// 2: title over subtitle; hairline gaps.
    pub const XXS: f32 = 2.0;
    /// 4: tight icon↔text; fine insets.
    pub const XS: f32 = 4.0;
    /// 6: compact control inset (list rows, cards, the gear).
    pub const SNUG: f32 = 6.0;
    /// 8: the base unit; default gap between sibling items.
    pub const SM: f32 = 8.0;
    /// 10: the transport-controls row.
    pub const COZY: f32 = 10.0;
    /// 12: control padding; medium gaps (seek row, form fields).
    pub const MD: f32 = 12.0;
    /// 16: pane/section padding and the grid gutter.
    pub const LG: f32 = 16.0;
    /// 24: gap between major sections; the nav's top padding.
    pub const XL: f32 = 24.0;
    pub const XXL: f32 = 32.0;

    // ── Semantic aliases: name the role, not the number, for cross-cutting use.
    /// Page / sidebar-section inset (16).
    pub const PANE: f32 = LG;
    /// Album-grid gap (16).
    pub const GUTTER: f32 = LG;
    /// Gap between major sections (24).
    pub const SECTION: f32 = XL;
}

/// Corner radius, in logical points. Mirrors and extends `rune::tok::radius`.
/// For a *circular* control use `size * 0.5`, not a radius token.
pub mod radius {
    /// 2: the collapsed-rail grabber pill.
    pub const XXS: f32 = 2.0;
    /// 4: status dots, small chips.
    pub const XS: f32 = 4.0;
    /// 6: nav items, list rows, cover thumbnails.
    pub const SM: f32 = 6.0;
    /// 8: cards, buttons, the settings gear.
    pub const MD: f32 = 8.0;
    pub const LG: f32 = 12.0;
    /// 16: large panels / cover art.
    pub const XL: f32 = 16.0;
    /// A pill: clamps to half the shorter side.
    pub const FULL: f32 = 9999.0;
}

/// Interaction feedback: one hover/press/selected system, mirroring the
/// original's `ThemeInteractions` (hover 0.1, selected 0.2, buttons 0.9) instead
/// of the per-element alpha guesses this app had grown. Apply as overlays:
///
/// - **Ghost / row / icon** control: `.hover(p.fg.alpha(fx::HOVER))` lays a 10 %
///   foreground wash (old app's `hover:bg-foreground/0.1`); `.press(..fx::PRESS)`
///   is one step up (the old app has no distinct press, this is extra tactile
///   feedback, kept subtle).
/// - **Filled** control (primary/accent fill): `.hover(p.bg.alpha(fx::HOVER_FILL))`
///   bleeds ~10 % of the page background through, reproducing the old app's
///   `hover:opacity-0.9` (the page shows *through* the button), Rune's hover is
///   an overlay, not an element opacity, so a bg wash is the faithful stand-in.
/// - **Selected / active** row: `fx::SELECTED` (0.2) foreground wash.
pub mod fx {
    /// Foreground wash on a ghost / row / icon control on hover (0.10).
    pub const HOVER: f32 = 0.10;
    /// One step stronger on press (0.16).
    pub const PRESS: f32 = 0.16;
    /// A selected / active list row's foreground wash (0.20).
    pub const SELECTED: f32 = 0.20;
    /// Page background bled through a filled control on hover (0.10), the
    /// faithful stand-in for the old app's `hover:opacity-0.9`.
    pub const HOVER_FILL: f32 = 0.10;
    /// Stronger bleed on press of a filled control (0.18).
    pub const PRESS_FILL: f32 = 0.18;
    /// A disabled control's opacity (old app's `disabled:opacity-0.5`).
    pub const DISABLED: f32 = 0.5;
}

/// Type tokens: `TextStyle` (size + weight; line-height derived) pairs that
/// replace inline `TextStyle::new(..)`. Sizes preserve the current design
/// exactly. Chain `.mono()` / `.lh()` etc. as needed (they are `const fn`).
pub mod type_ {
    use rune::TextStyle;

    /// 11.5 / 600: an uppercase section eyebrow (e.g. "NOW PLAYING").
    pub const SECTION: TextStyle = TextStyle::new(11.5, 600.0);
    /// 12 / 400: subtitles and meta lines (artist under title, timestamps).
    pub const CAPTION: TextStyle = TextStyle::new(12.0, 400.0);
    /// 12 / 500: chips; the mono version caption base (`.mono()`).
    pub const LABEL: TextStyle = TextStyle::new(12.0, 500.0);
    /// 13 / 400: body copy (matches `rune::tok::type_::BODY`).
    pub const BODY: TextStyle = TextStyle::new(13.0, 400.0);
    /// 14 / 400: a queue / track-list row title.
    pub const ITEM: TextStyle = TextStyle::new(14.0, 400.0);
    /// 14 / 500: a card or now-playing track title (medium weight).
    pub const ITEM_STRONG: TextStyle = TextStyle::new(14.0, 500.0);
    /// 16 / 500 / 24, an album/media-card title (the old app's `text-base
    /// font-medium` card heading).
    pub const CARD_TITLE: TextStyle = TextStyle::new(16.0, 500.0).lh(24.0);
    /// 14 / 400 / 18, a media-card subtitle (explicit so the grid row stride can
    /// share the exact line height instead of mirroring rune's derived default).
    pub const CARD_SUBTITLE: TextStyle = TextStyle::new(14.0, 400.0).lh(18.0);
    /// 14 / 600: the now-playing panel title.
    pub const TITLE: TextStyle = TextStyle::new(14.0, 600.0);
    /// 20 / 600: a page / section heading (the old app's settings `h2`).
    pub const HEADING: TextStyle = TextStyle::new(20.0, 600.0);
    /// 32 / 700: a detail-page display title (the old app's AlbumPage `text-4xl
    /// font-bold` = 36, trimmed a touch for our narrower pane).
    pub const DISPLAY: TextStyle = TextStyle::new(32.0, 700.0);
    /// 20 / 600: the sidebar nav labels.
    pub const NAV: TextStyle = TextStyle::new(20.0, 600.0);
}

/// The one responsive breakpoint. Below this logical window width the shell is
/// single-pane "mobile" (the old app's Tailwind `sm`, 640 px); at or above it the
/// desktop rail-plus-content layout applies. This is the ONLY place the raw value
/// lives: every "is this width mobile?" decision goes through [`Viewport`].
pub mod breakpoint {
    /// Mobile/desktop cutover, logical px (Tailwind `sm`).
    pub const MOBILE: f32 = 640.0;
}

/// Which layout a given width calls for. The whole app's vocabulary for screen
/// size, so no view hand-rolls a `width < 640` comparison (enforced by
/// `mobile_is_only_decided_through_the_viewport` in the main test module).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LayoutMode {
    /// Narrow: single-pane, the sidebar is a full-screen menu.
    Mobile,
    /// Wide: the sidebar is a rail beside the content.
    Desktop,
}

impl LayoutMode {
    /// True in [`LayoutMode::Mobile`].
    pub fn is_mobile(self) -> bool {
        matches!(self, LayoutMode::Mobile)
    }
}

/// A per-frame snapshot of the window's responsive state: its logical width and
/// the mode that width resolves to. Threaded through the view tree like `scale`;
/// any view that adapts to width reads `vp.is_mobile()` rather than comparing
/// against a literal. Derived once in `view()` from the committed root width.
#[derive(Clone, Copy, Debug)]
pub struct Viewport {
    /// The classified logical width (window width, or a pane width where a view
    /// classifies its own content box, e.g. the track list).
    pub width: f32,
    /// The mode `width` resolves to.
    pub mode: LayoutMode,
}

impl Viewport {
    /// Classify a logical width into a [`LayoutMode`]. The ONE reader of
    /// [`breakpoint::MOBILE`]. Strict less-than: a width exactly at the breakpoint
    /// is already [`LayoutMode::Desktop`].
    pub fn from_width(width: f32) -> Self {
        let mode = if width < breakpoint::MOBILE {
            LayoutMode::Mobile
        } else {
            LayoutMode::Desktop
        };
        Viewport { width, mode }
    }

    /// True when the (classified) width is [`LayoutMode::Mobile`].
    pub fn is_mobile(self) -> bool {
        self.mode.is_mobile()
    }
}

#[cfg(test)]
mod tests {
    use super::{LayoutMode, Viewport, breakpoint};

    #[test]
    fn width_below_breakpoint_is_mobile() {
        let vp = Viewport::from_width(639.0);
        assert_eq!(vp.mode, LayoutMode::Mobile);
        assert!(vp.is_mobile());
        assert_eq!(vp.width, 639.0);
    }

    #[test]
    fn width_at_or_above_breakpoint_is_desktop() {
        // Strict less-than: exactly the breakpoint is already desktop.
        assert_eq!(
            Viewport::from_width(breakpoint::MOBILE).mode,
            LayoutMode::Desktop
        );
        assert_eq!(Viewport::from_width(641.0).mode, LayoutMode::Desktop);
        assert!(!Viewport::from_width(641.0).is_mobile());
    }

    #[test]
    fn layout_mode_is_mobile_predicate() {
        assert!(LayoutMode::Mobile.is_mobile());
        assert!(!LayoutMode::Desktop.is_mobile());
    }
}
