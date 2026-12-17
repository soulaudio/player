//! Reusable multi-value form inputs, built from `rune` primitives + the theme so
//! any multi-value field across the app can reuse them (the Metadata Manager's
//! artists / genres today). A [`token_field`] shows the current values as
//! removable chips plus an inline add-affordance. Generic over
//! [`State`](crate::State) via callbacks, so it is not coupled to one field.
#![forbid(unsafe_code)]

use rune::{Cursor, El, el, icon, row, text};

use crate::State;
use crate::theme::Palette;
use crate::ui::{fx, radius, space, type_};
use crate::views::icons;

/// A tag / token input. `values` renders as removable chips; the add-affordance
/// is either a live text input (when `active`, bound through `on_edit`, Enter
/// commits via `on_add`) or a muted "+ add" button that calls `on_begin` to
/// focus it. Each chip's x calls `on_remove(index)`. The `add_label` is both the
/// button text and the input placeholder (e.g. "Add artist").
#[allow(clippy::too_many_arguments)]
pub(crate) fn token_field(
    key: &str,
    values: &[String],
    edit: &rune::TextEdit,
    active: bool,
    add_label: String,
    p: &Palette,
    on_begin: impl Fn(&mut State) + 'static,
    on_add: impl Fn(&mut State) + 'static,
    on_remove: impl Fn(&mut State, usize) + Clone + 'static,
    on_edit: impl Fn(&mut State) -> &mut rune::TextEdit + Copy + 'static,
) -> El {
    let mut field = row()
        .key(key.to_string())
        .flex_wrap()
        .center_y()
        .gap(space::XS)
        .grow(1.0)
        .min_w(0.0);
    for (i, v) in values.iter().enumerate() {
        let rm = on_remove.clone();
        field = field.child(chip(key, i, v, p, move |s: &mut State| rm(s, i)));
    }
    if active {
        field = field.child(
            rune::text_input(edit, type_::ITEM)
                .key(format!("{key}-add"))
                .single_line()
                .grow(1.0)
                .min_w(90.0)
                .color(p.fg)
                .placeholder(add_label, p.text_secondary)
                .on_edit(on_edit)
                .on_submit(move |s: &mut State, _tx| on_add(s)),
        );
    } else {
        field = field.child(
            row()
                .key(format!("{key}-add"))
                .role("button")
                .label(add_label.clone())
                .focusable(true)
                .center_y()
                .gap(space::XXS)
                .px(space::SM)
                .py(space::XXS)
                .radius(radius::FULL)
                .border(1.0, p.border)
                .cursor(Cursor::Pointer)
                .hover(p.fg.alpha(fx::HOVER))
                .child(icon(&icons::PLUS, 12.0).color(p.text_secondary))
                .child(text(add_label).font(type_::CAPTION).color(p.text_secondary))
                .on_press(on_begin),
        );
    }
    field
}

/// One removable chip (pill): the value plus an x that calls `on_remove`.
fn chip(
    key: &str,
    i: usize,
    value: &str,
    p: &Palette,
    on_remove: impl Fn(&mut State) + 'static,
) -> El {
    row()
        .key(format!("{key}-chip-{i}"))
        .center_y()
        .gap(space::XS)
        .pl(space::SM)
        .pr(space::XXS)
        .py(space::XXS)
        .radius(radius::FULL)
        .min_w(0.0)
        .fill(p.primary.alpha(0.16))
        // A long single value (a verbose artist credit) caps + ellipsizes rather
        // than overflowing the field; short values keep their natural width.
        .child(
            text(value.to_string())
                .font(type_::CAPTION)
                .color(p.fg)
                .max_w(220.0)
                .min_w(0.0)
                .truncate(),
        )
        .child(
            el().key(format!("{key}-chip-{i}-x"))
                .role("button")
                .label(t!("form.removeToken", value => value.to_string()).to_string())
                .focusable(true)
                .center()
                .w(16.0)
                .h(16.0)
                .radius(radius::FULL)
                .cursor(Cursor::Pointer)
                .hover(p.fg.alpha(fx::HOVER))
                .child(icon(&icons::X, 11.0).color(p.text_secondary))
                .on_press(on_remove),
        )
}
