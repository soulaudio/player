//! Home full-width sections: Genres and the crate-digging band.
#![forbid(unsafe_code)]

use rune::{El, col};

use crate::State;
use crate::theme::Palette;

#[allow(dead_code)] // wired in Task 4
pub(super) fn genres_section(_s: &State, _p: &Palette, _pane_w: f32, _scale: f32) -> El {
    col().key("home-genres")
}

#[allow(dead_code)] // wired in Task 4
pub(super) fn crate_digging(_s: &State, _p: &Palette, _pane_w: f32, _scale: f32) -> El {
    col().key("home-crate")
}
