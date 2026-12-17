//! Reusable multi-value form inputs, built from `rune` primitives + the theme so
//! any multi-value field across the app can reuse them (the Metadata Manager's
//! artists / genres today). A [`token_field`] shows the current values as
//! removable chips plus an inline add-affordance. Generic over
//! [`State`](crate::State) via callbacks, so it is not coupled to one field.
#![forbid(unsafe_code)]

use rune::{Align, Cursor, El, ScrollSpec, Side, WheelEvent, col, el, icon, row, text};

use crate::State;
use crate::close_dropdown;
use crate::theme::Palette;
use crate::ui::{fx, radius, space, type_};
use crate::views::icons;

/// Gap between a multi-select trigger and its opened panel.
const GAP: f32 = 4.0;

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
    value_max_w: f32,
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
        field = field.child(chip(key, i, v, value_max_w, p, move |s: &mut State| {
            rm(s, i);
        }));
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

/// One removable chip (pill): the value (capped at `value_max_w` then ellipsized)
/// plus an x that calls `on_remove`.
pub(crate) fn chip(
    key: &str,
    i: usize,
    value: &str,
    value_max_w: f32,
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
                .max_w(value_max_w)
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

/// A multi-value TRIGGER: the selected `values` as removable chips plus a "+ add"
/// button that calls `on_open` to open the searchable [`multi_select_panel`]
/// (mounted separately at the window root). `trigger_key` is the panel's anchor.
#[allow(clippy::too_many_arguments)]
pub(crate) fn multi_select_trigger(
    key: &str,
    trigger_key: &str,
    values: &[String],
    add_label: String,
    open: bool,
    value_max_w: f32,
    p: &Palette,
    on_open: impl Fn(&mut State) + 'static,
    on_remove: impl Fn(&mut State, usize) + Clone + 'static,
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
        field = field.child(chip(key, i, v, value_max_w, p, move |s: &mut State| {
            rm(s, i);
        }));
    }
    let border = if open { p.primary } else { p.border };
    field.child(
        row()
            .key(trigger_key.to_string())
            .role("button")
            .label(add_label.clone())
            .focusable(true)
            .center_y()
            .gap(space::XXS)
            .px(space::SM)
            .py(space::XXS)
            .radius(radius::FULL)
            .border(1.0, border)
            .cursor(Cursor::Pointer)
            .hover(p.fg.alpha(fx::HOVER))
            .child(icon(&icons::PLUS, 12.0).color(p.text_secondary))
            .child(text(add_label).font(type_::CAPTION).color(p.text_secondary))
            .on_press(on_open),
    )
}

/// The searchable multi-select POPOVER for a [`multi_select_trigger`]. Mount at
/// the window ROOT (via the overlay layer), anchored to `anchor_key`: a search
/// input over the filtered `options`, each a toggle row (checked when selected;
/// a click toggles it and keeps the panel open), an optional trailing "create"
/// row, and an empty state. Light-dismiss like the app dropdown: an outside
/// press or a scroll closes it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn multi_select_panel(
    anchor_key: &str,
    options: &[String],
    query: &rune::TextEdit,
    selected: &[String],
    search_placeholder: String,
    create_label: Option<String>,
    empty_label: String,
    p: &Palette,
    on_query: impl Fn(&mut State) -> &mut rune::TextEdit + Copy + 'static,
    on_toggle: impl Fn(&mut State, String) + Clone + 'static,
    on_add_query: impl Fn(&mut State) + Clone + 'static,
) -> El {
    let submit_add = on_add_query.clone();
    let mut menu = col()
        .key(format!("{anchor_key}-menu"))
        .anchored_fit(anchor_key, Side::Bottom, Align::Start, GAP)
        .focus_group()
        .focus_return(anchor_key.to_string())
        .fill(p.card)
        .radius(radius::MD)
        .border_sides([1.0, 1.0, 1.0, 1.0], p.border)
        .padding(space::XXS)
        .gap(space::XXS)
        .min_w(240.0)
        .min_h(0.0)
        .child(
            rune::text_input(query, type_::BODY)
                .key(format!("{anchor_key}-search"))
                .single_line()
                .w_full()
                .color(p.fg)
                .placeholder(search_placeholder, p.text_secondary)
                .on_edit(on_query)
                .on_submit(move |s: &mut State, _tx| submit_add(s)),
        );
    let mut list = col()
        .key(format!("{anchor_key}-opts"))
        .gap(space::XXS)
        .min_h(0.0);
    if options.is_empty() && create_label.is_none() {
        list = list.child(
            row()
                .key(format!("{anchor_key}-empty"))
                .px(space::MD)
                .py(space::SM)
                .child(text(empty_label).color(p.text_secondary)),
        );
    }
    for opt in options {
        let is_sel = selected.iter().any(|s| s.eq_ignore_ascii_case(opt));
        let tog = on_toggle.clone();
        let opt_owned = opt.clone();
        let mut optrow = row()
            .key(format!("{anchor_key}-opt-{opt}"))
            .role("option")
            .label(opt.clone())
            .focusable(true)
            .focus_selected(is_sel)
            .w_full()
            .center_y()
            .gap(space::SM)
            .px(space::MD)
            .py(space::SM)
            .radius(radius::SM)
            .cursor(Cursor::Pointer)
            .hover(p.fg.alpha(0.06))
            .child(text(opt.clone()).color(p.fg).grow(1.0).truncate());
        if is_sel {
            optrow = optrow
                .fill(p.primary.alpha(0.14))
                .child(icon(&icons::CHECK, 16.0).color(p.primary));
        }
        list = list.child(optrow.on_press(move |s: &mut State| tog(s, opt_owned.clone())));
    }
    menu = menu.child(
        col()
            .key(format!("{anchor_key}-scroll"))
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .max_h(260.0)
            .min_h(0.0)
            .child(list),
    );
    if let Some(label) = create_label {
        menu = menu.child(
            row()
                .key(format!("{anchor_key}-create"))
                .role("option")
                .label(label.clone())
                .focusable(true)
                .w_full()
                .center_y()
                .gap(space::SM)
                .px(space::MD)
                .py(space::SM)
                .radius(radius::SM)
                .cursor(Cursor::Pointer)
                .hover(p.fg.alpha(0.06))
                .child(icon(&icons::PLUS, 14.0).color(p.primary))
                .child(text(label).color(p.fg).grow(1.0).truncate())
                .on_press(move |s: &mut State| on_add_query(s)),
        );
    }
    el().key(format!("{anchor_key}-overlay"))
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .child(
            el().key(format!("{anchor_key}-backdrop"))
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .fill(p.card.alpha(0.0))
                .on_press(close_dropdown)
                .on_wheel(|s: &mut State, _ev: WheelEvent, _tx| {
                    close_dropdown(s);
                    true
                })
                .role("group"),
        )
        .child(menu)
}
