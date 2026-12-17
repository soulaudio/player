//! The "Radio" settings card (Music Data tab): one opt-in toggle that lets a
//! similar-tracks radio autoplay after the queue ends. Default off, per ADR 0001.
#![forbid(unsafe_code)]

use rune::El;

use super::{card, heading, switch_row};
use crate::State;
use crate::theme::Palette;

pub(super) fn radio_card(s: &State, p: &Palette) -> El {
    card("radio-card", p)
        .child(heading(
            t!("settings.radio.title").to_string(),
            t!("settings.radio.desc").to_string(),
            p,
        ))
        .child(switch_row(
            "radio-autoplay",
            t!("settings.radio.enable").to_string(),
            t!("settings.radio.enableDesc").to_string(),
            s.radio_autoplay,
            true,
            |s: &mut State| crate::set_radio_autoplay(s, !s.radio_autoplay),
            p,
        ))
}
