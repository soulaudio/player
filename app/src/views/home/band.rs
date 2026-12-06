//! The Home featured band (big Time-Capsule tile + small Recently-Played/Random tiles).
#![forbid(unsafe_code)]

use rune::{El, col};

use crate::State;
use crate::theme::Palette;

/// The featured bento band. Real implementation lands in a later task.
#[allow(dead_code)] // wired in Task 4
pub(super) fn featured_band(_s: &State, _p: &Palette, _pane_w: f32, _scale: f32) -> El {
    col().key("home-band")
}
