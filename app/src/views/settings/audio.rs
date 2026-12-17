//! Audio settings: the output-device, ReplayGain, and DSP/EQ pipeline UI.

use super::*;

pub(crate) fn audio_pipeline(s: &State, p: &Palette, cx: &Cx<State>, mobile: bool) -> El {
    use crate::views::signal_path::{decode_value, resample_value, source_value};
    let nothing = || t!("player.nothingPlaying").to_string();
    let source_v = s.signal_path.map_or_else(nothing, |x| {
        format!("{}  →  {}", source_value(&x), decode_value(&x))
    });
    let resample_v = s.signal_path.map_or_else(nothing, |x| resample_value(&x));
    let rs_accent = if s.signal_path.is_some_and(|x| x.resampling) {
        p.accent
    } else {
        p.primary
    };
    // The signal-path stages, flush (gap 0) so each `pipeline_arrow` wire visibly
    // bridges one card into the next.
    let pipeline = col()
        .w_full()
        .gap(space::NONE)
        .child(readout_card(
            "sp-stage-source",
            &icons::MUSIC,
            t!("player.signalPath.source").to_string(),
            source_v,
            p.primary,
            p,
        ))
        .child(pipeline_arrow(p))
        .child(replaygain_card(s, p))
        .child(pipeline_arrow(p))
        .child(readout_card(
            "sp-stage-resample",
            &icons::REPEAT,
            t!("player.signalPath.resample").to_string(),
            resample_v,
            rs_accent,
            p,
        ))
        .child(pipeline_arrow(p))
        .child(eq_card(s, p, cx, mobile))
        .child(pipeline_arrow(p))
        .child(output_card(s, p))
        .child(pipeline_arrow(p))
        .child(exclusive_card(s, p));
    // DSP profiles snapshot ONLY the DSP chain (nothing else on this page), so the
    // switcher/manage bar lives INSIDE the DSP card (see `eq_card`), not pinned to
    // the whole page.
    col()
        .key("settings-content")
        .w_full()
        .gap(space::MD)
        .child(pipeline)
}

/// Map a 0..1 slider position onto the ±[`GAIN_LIMIT_DB`] dB range, rounded to
/// 0.1 dB.
pub(crate) fn slider_to_db(v: f32) -> f32 {
    let db = -GAIN_LIMIT_DB + v * 2.0 * GAIN_LIMIT_DB;
    (db * 10.0).round() / 10.0
}

/// A dB value's 0..1 position on the ±[`GAIN_LIMIT_DB`] slider.
pub(crate) fn db_to_slider(db: f32) -> f32 {
    ((db + GAIN_LIMIT_DB) / (2.0 * GAIN_LIMIT_DB)).clamp(0.0, 1.0)
}

/// The profile switcher's dropdown key (its open state + panel anchor).
pub(crate) const PROFILE_PICKER: &str = "profile-picker";
/// The inline profile-rename text field's key (distinct from the Rename button's
/// `profile-rename`, so the two never collide while renaming).
pub(crate) const PROFILE_RENAME: &str = "profile-rename-field";

/// The `(id, label)` choices for the profile switcher dropdown, one per saved
/// profile, keyed by index so picking one calls `switch_profile`.
pub(crate) fn profile_options(s: &State) -> Vec<(String, String)> {
    s.profile_set
        .profiles()
        .iter()
        .enumerate()
        .map(|(i, p)| (i.to_string(), p.name.clone()))
        .collect()
}

/// A small square icon button for the profile bar. Disabled = greyed, not focusable,
/// no handler (used for Delete when only one profile remains). `label` is the
/// accessible name / tooltip (already localized).
pub(crate) fn profile_icon_btn(
    key: &str,
    glyph: &'static Icon,
    label: String,
    enabled: bool,
    p: &Palette,
    on: impl Fn(&mut State) + 'static,
) -> El {
    let tint = if enabled {
        p.text_secondary
    } else {
        p.text_secondary.alpha(0.35)
    };
    let btn = el()
        .key(key.to_string())
        .role("button")
        .label(label)
        .focusable(enabled)
        .size(28.0, 28.0)
        .center()
        .radius(radius::SM)
        .child(icon(glyph, 16.0).color(tint));
    if enabled {
        btn.cursor(Cursor::Pointer)
            .hover(p.fg.alpha(0.06))
            .on_press(move |st: &mut State| on(st))
    } else {
        btn
    }
}

/// Like [`profile_icon_btn`] but the handler gets the transaction (to open a file
/// dialog for import / export).
pub(crate) fn profile_icon_btn_tx(
    key: &str,
    glyph: &'static Icon,
    label: String,
    p: &Palette,
    on: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    el().key(key.to_string())
        .role("button")
        .label(label)
        .focusable(true)
        .size(28.0, 28.0)
        .center()
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .hover(p.fg.alpha(0.06))
        .child(icon(glyph, 16.0).color(p.text_secondary))
        .on_press_tx(move |st: &mut State, tx: &mut Tx| on(st, tx))
}

/// The profile bar at the top of the DSP card: the switcher (a themed dropdown, or an
/// inline text field while renaming) on the left, and New / Duplicate / Rename /
/// Delete | Import / Export icon buttons on the right. Delete is disabled when only one
/// profile remains (there must always be at least one).
pub(crate) fn profile_bar(s: &State, p: &Palette) -> El {
    let switcher: El = if s.profile_rename.is_some() {
        text_input(&s.profile_rename_buf, type_::ITEM_STRONG)
            .key(PROFILE_RENAME)
            .single_line()
            .grow(1.0)
            .px(space::SM)
            .py(space::XXS)
            .radius(radius::SM)
            .fill(p.primary.alpha(0.16))
            .color(p.fg)
            .on_edit(|st: &mut State| &mut st.profile_rename_buf)
            .on_submit(|st: &mut State, _tx| commit_profile_rename(st))
    } else {
        let name = s.profile_set.active().map_or_default(|pr| pr.name.clone());
        dropdown::trigger(
            PROFILE_PICKER,
            name,
            t!("settings.profileSwitcher").to_string(),
            p,
        )
        .grow(1.0)
    };
    let can_delete = s.profile_set.len() > 1;
    row()
        .key("profile-bar")
        .w_full()
        // Wrap the icon buttons below the switcher on a narrow pane instead of
        // overflowing; the grow-ing switcher holds the first line on a wide one.
        .flex_wrap()
        .center_y()
        .gap(space::XS)
        .child(switcher)
        .child(profile_icon_btn(
            "profile-new",
            &icons::PLUS,
            t!("settings.profileNew").to_string(),
            true,
            p,
            new_profile,
        ))
        .child(profile_icon_btn(
            "profile-duplicate",
            &icons::COPY,
            t!("settings.profileDuplicate").to_string(),
            true,
            p,
            duplicate_profile,
        ))
        .child(profile_icon_btn(
            "profile-rename",
            &icons::PENCIL,
            t!("settings.profileRename").to_string(),
            true,
            p,
            start_profile_rename,
        ))
        .child(profile_icon_btn(
            "profile-delete",
            &icons::TRASH,
            t!("settings.profileDelete").to_string(),
            can_delete,
            p,
            delete_profile,
        ))
        // A hairline divider between manage and import/export.
        .child(el().w(1.0).h(16.0).radius(radius::FULL).fill(p.border))
        .child(profile_icon_btn_tx(
            "profile-import",
            &icons::DOWNLOAD,
            t!("settings.profileImport").to_string(),
            p,
            |_st, tx| {
                tx.open_file(
                    FileDialogOptions {
                        title: t!("settings.profileImport").to_string(),
                        ..Default::default()
                    }
                    .filter("DSP profile (*.json)", &["json"]),
                    move |s: &mut State, result, _tx| {
                        if let Ok(Some(path)) = result {
                            import_profile(s, &path);
                        }
                    },
                );
            },
        ))
        .child(profile_icon_btn_tx(
            "profile-export",
            &icons::UPLOAD,
            t!("settings.profileExport").to_string(),
            p,
            |_st, tx| {
                tx.save_file(
                    FileDialogOptions {
                        title: t!("settings.profileExport").to_string(),
                        file_name: Some("profile.json".into()),
                        ..Default::default()
                    }
                    .filter("DSP profile (*.json)", &["json"]),
                    move |s: &mut State, result, _tx| {
                        if let Ok(Some(path)) = result {
                            export_profile(s, &path);
                        }
                    },
                );
            },
        ))
}

/// The **DSP chain** stage: an ordered list of expandable DSP unit cards (EQ is
/// the only kind today), each flowing into the next, plus an "+ Add DSP" control.
/// There is no master toggle, every unit card owns its own enable. The stage dot
/// goes accent when ANY enabled unit is actively shaping the signal.
pub(crate) fn eq_card(s: &State, p: &Palette, cx: &Cx<State>, mobile: bool) -> El {
    let shaping = (0..s.dsp_units.len()).any(|i| {
        unit_enabled(s, i)
            && (unit_preamp(s, i).abs() > 0.05 || unit_bands(s, i).iter().any(|b| b.affects()))
    });
    let mut card = card("sp-stage-dsp", p).child(stage_header(
        if shaping { p.accent } else { p.primary },
        &icons::SETTINGS,
        t!("player.signalPath.dsp").to_string(),
        None,
        // No master toggle: each unit card has its own.
        None,
        false,
        p,
    ));
    // DSP profiles: switch/manage the saved DSP chains. A profile snapshots ONLY this
    // card's chain, so the bar lives here (labelled), not pinned to the page top.
    card = card.child(
        col()
            .key("dsp-profiles")
            .w_full()
            .gap(space::XS)
            .child(
                text(t!("settings.dspProfiles").to_string())
                    .font(type_::LABEL)
                    .color(p.text_secondary),
            )
            .child(profile_bar(s, p)),
    );
    // One expandable unit card per position, in processing order; a drop line marks
    // the GAP the dragged card will land in. Moving a card DOWN (to > from) it lands
    // *after* `to`, so the line sits before `to + 1` (or at the very end); moving it
    // UP it lands before `to`. (Drawing the line before `to` in both directions put
    // it on the wrong side when dragging downward.)
    let line_slot = s.dsp_drag.and_then(|(from, to)| match to.cmp(&from) {
        std::cmp::Ordering::Equal => None,
        std::cmp::Ordering::Greater => Some(to + 1),
        std::cmp::Ordering::Less => Some(to),
    });
    let drop_line = |p: &Palette| {
        el().key("dsp-drop")
            .w_full()
            .h(2.0)
            .radius(radius::FULL)
            .fill(p.accent)
    };
    for i in 0..s.dsp_units.len() {
        if line_slot == Some(i) {
            card = card.child(drop_line(p));
        }
        card = card.child(dsp_card(i, s, p, cx, mobile));
    }
    if line_slot == Some(s.dsp_units.len()) {
        card = card.child(drop_line(p));
    }
    card.child(add_dsp_control(p))
}

/// A disclosure chevron sized for a card / section header (a 16 px `chevron-down`
/// icon, bigger than a text glyph): points down when `expanded`, right when
/// collapsed. Shared by the DSP card and the band-list headers. Its accessible
/// name swaps between "Expand"/"Collapse" with `expanded`, since the chevron
/// carries no text of its own (just the rotating icon).
pub(crate) fn expand_chevron(
    expanded: bool,
    key: String,
    p: &Palette,
    on: impl Fn(&mut State) + 'static,
) -> El {
    let caret = icon(&icons::CHEVRON_DOWN, 16.0).color(p.text_secondary);
    let caret = if expanded {
        caret
    } else {
        caret.rotate(-std::f32::consts::FRAC_PI_2)
    };
    let label = if expanded {
        t!("settings.collapse").to_string()
    } else {
        t!("settings.expand").to_string()
    };
    el().key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .px(space::XXS)
        .center()
        .child(caret)
        .on_press(move |st: &mut State| on(st))
}

/// One **DSP unit card** (keyed by POSITION, never a unit id): an always-visible
/// header, reorder grip · expand chevron · type label · enable · remove, and,
/// when expanded, the unit's body (preamp + response graph + band table). The body
/// dims when the unit is disabled.
pub(crate) fn dsp_card(i: usize, s: &State, p: &Palette, cx: &Cx<State>, mobile: bool) -> El {
    let enabled = unit_enabled(s, i);
    let expanded = s.dsp_expanded.get(i).copied().unwrap_or(false);
    let dragged = s.dsp_drag.map(|(from, _)| from) == Some(i);
    // Expand/collapse chevron (points down when open, right when collapsed).
    let chevron = expand_chevron(expanded, format!("dsp-expand-{i}"), p, move |st| {
        toggle_dsp_expanded(st, i);
    });
    // The unit title: "<name> (EQ)" when the user has named it, else just its type
    // ("EQ"). Double-click it to rename the unit; while renaming it becomes an inline
    // text field bound to the shared rename buffer (mirrors the number editor).
    let name_key = format!("dsp-name-{i}");
    let label: El = if s.dsp_rename == Some(i) {
        text_input(&s.dsp_rename_buf, type_::ITEM_STRONG)
            .key(name_key)
            .single_line()
            .min_w(96.0)
            .px(space::XXS)
            .radius(radius::SM)
            .fill(p.primary.alpha(0.16))
            .color(p.fg)
            .on_edit(|st: &mut State| &mut st.dsp_rename_buf)
            .on_submit(|st: &mut State, _tx| commit_dsp_rename(st))
    } else {
        let label_text = match s.dsp_units.get(i).and_then(DspUnit::name) {
            Some(n) => format!("{n} (EQ)"),
            None => "EQ".to_string(),
        };
        text(label_text)
            .font(type_::ITEM_STRONG)
            .color(if enabled { p.fg } else { p.text_secondary })
            .key(name_key)
            .role("button")
            .focusable(true)
            .cursor(Cursor::Pointer)
            // Truncate a long user-renamed unit so it never pushes the trailing
            // pencil/On/remove chips off a narrow card.
            .truncate()
            .on_double_press(move |st: &mut State| start_dsp_rename(st, i))
    };
    // Drag-reorder grip. Cards vary wildly in height (an expanded card is many times
    // a collapsed one), so a fixed row-height → slot mapping lands way off. Instead
    // snap the drop target to whichever card the pointer is actually over, via
    // `Tx::element_at_in`, exact regardless of card heights.
    let grip = el()
        .key(format!("dsp-grip-{i}"))
        .role("button")
        .label(t!("queue.reorder").to_string())
        .size(space::MD, DSP_ROW_H)
        .center()
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .child(icon(&icons::GRIP, 12.0).color(p.text_secondary.alpha(0.6)))
        .on_drag(
            move |st: &mut State, d: &mut rune::Drag, tx: &mut Tx| match d.phase {
                rune::Phase::Down => st.dsp_drag = Some((i, i)),
                rune::Phase::Move => {
                    let [px, py] = d.window_point();
                    tx.element_at_in("sp-stage-dsp", px, py, |st: &mut State, picked, _tx| {
                        let Some((from, cur)) = st.dsp_drag else {
                            return;
                        };
                        // Snap to the card under the pointer; keep the current
                        // target when the pointer is off the cards (gaps/edges).
                        let to = picked
                            .as_ref()
                            .and_then(dsp_card_index_from_pick)
                            .unwrap_or(cur);
                        st.dsp_drag = Some((from, to));
                    });
                }
                rune::Phase::Up => {
                    if let Some((from, to)) = st.dsp_drag.take() {
                        // Abort on Escape / a cancelled gesture; the reorder persists the
                        // profile + re-pushes the chain, so a cancel must not commit it.
                        if !d.cancelled() {
                            reorder_dsp_units(st, from, to);
                        }
                    }
                }
            },
        );
    // Per-unit enable chip (the old header On/Off styling).
    let (en_fill, en_fg) = if enabled {
        (p.primary.alpha(0.16), p.primary)
    } else {
        (p.muted, p.text_secondary)
    };
    let enable = chip_btn(
        format!("dsp-en-{i}"),
        if enabled { "On" } else { "Off" }.into(),
        en_fill,
        en_fg,
        move |st| set_dsp_unit_enabled(st, i, !enabled),
    );
    let remove = chip_btn(
        format!("dsp-rm-{i}"),
        "✕".into(),
        p.muted,
        p.text_secondary,
        move |st| remove_dsp_unit(st, i),
    );
    // Armed = this card is "selected" for wheel edits (click into it to arm). Shown as
    // an accent outline + a lit pencil; clicking the pencil toggles it.
    let armed = crate::dsp_card_armed(s, i);
    let pencil = {
        let (pc, tip) = if armed {
            (
                p.primary,
                "Editing this card: scroll a node or value to adjust. Click to stop editing.",
            )
        } else {
            (
                p.text_secondary.alpha(0.5),
                "Edit this card: scroll a node or value to adjust. Click a node, a value, or this icon to start.",
            )
        };
        el().key(format!("dsp-edit-{i}"))
            .role("button")
            .label(t!("settings.eqEditCard").to_string())
            .help(tip.to_string())
            .focusable(true)
            .cursor(Cursor::Pointer)
            .px(space::XXS)
            .center()
            .child(icon(&icons::PENCIL, 14.0).color(pc))
            .on_press(move |st: &mut State| {
                if crate::dsp_card_armed(st, i) {
                    crate::disarm_dsp_card(st);
                } else {
                    crate::arm_dsp_card(st, i);
                }
            })
    };
    let header = row()
        .w_full()
        .center_y()
        .gap(space::SM)
        .child(grip)
        .child(chevron)
        // The label grows and absorbs the slack (so it is also the spacer that
        // pushes the trailing chips to the right edge); `min_w(0)` lets it truncate
        // rather than overflow when the card is narrow.
        .child(label.grow(1.0).min_w(0.0))
        .child(pencil)
        .child(enable)
        .child(remove);
    let mut unit_card = col()
        .key(format!("dsp-card-{i}"))
        .w_full()
        .gap(space::SM)
        // A bordered inset panel on the page surface, so each unit reads as its own
        // card within the DSP stage card. An armed card gets an accent outline.
        .fill(p.bg)
        .radius(radius::MD)
        .border_sides(
            if armed { [1.6; 4] } else { [1.0; 4] },
            if armed { p.primary } else { p.border },
        )
        .padding(space::MD)
        .child(header);
    if armed {
        // While this card is armed, a press ANYWHERE outside it disarms it (and still
        // reaches whatever was pressed, in one click), so scrolling the settings page
        // past the EQ no longer nudges bands and the wheel falls through to the page
        // scroll again. A press inside keeps it armed for editing. This is the same
        // dismiss-and-propagate `on_any_press` hook the context menu uses: `ev` arrives
        // in the card's own coordinates, so a press outside its [0,w]x[0,h] box is one
        // that landed elsewhere.
        unit_card = unit_card.on_any_press(
            move |st: &mut State,
                  _btn: rune::PointerButton,
                  ev: rune::PointerEvent,
                  _tx: &mut rune::Tx| {
                if ev.x < 0.0 || ev.y < 0.0 || ev.x > ev.w || ev.y > ev.h {
                    crate::disarm_dsp_card(st);
                }
            },
        );
    }
    if expanded {
        // Preamp slider (same ± range as a band; commits live), keyed per unit.
        let preamp = unit_preamp(s, i);
        let apply_preamp = move |st: &mut State, v: f32| set_eq_preamp(st, i, slider_to_db(v));
        let slider_key = format!("eq-preamp-{i}");
        let dragging = s.dragging_slider.as_deref() == Some(slider_key.as_str());
        // Per-card auto-headroom ("prevent clipping"): fold a transparent pull-down into
        // THIS card's preamp so its own boosts can't clip. Per card (not the whole chain),
        // and independent of the always-on output limiter that guards the final signal.
        let auto_headroom = s
            .dsp_units
            .get(i)
            .and_then(|u| u.as_eq())
            .is_none_or(|e| e.auto_headroom);
        // How much that auto-headroom is actually pulling this card down right now (<= 0),
        // surfaced next to the preamp so the transparent level cost is visible, not hidden.
        let applied_headroom = if auto_headroom {
            soul_player_host::headroom_db(unit_bands(s, i), preamp)
        } else {
            0.0
        };
        let mut preamp_head = row().w_full().center_y().gap(space::XS).child(
            text(t!("settings.preamp").to_string())
                .color(p.text_secondary)
                .grow(1.0)
                .shrink(),
        );
        if applied_headroom < -0.05 {
            preamp_head = preamp_head.child(
                text(
                    t!("settings.eqHeadroomApplied", db => format!("{applied_headroom:.1}"))
                        .to_string(),
                )
                .font(type_::CAPTION)
                .color(p.accent.alpha(0.9)),
            );
        }
        let preamp_row = col()
            .key(format!("eq-preamp-row-{i}"))
            .w_full()
            .gap(space::XS)
            .child(preamp_head.child(text(format!("{preamp:+.1} dB")).color(p.text_secondary)))
            .child(row().w_full().child(slider(
                &slider_key,
                db_to_slider(preamp),
                dragging,
                cx,
                p,
                apply_preamp,
                apply_preamp,
            )));
        // Body: preamp + prevent-clipping + parametric response-curve graph + band table.
        // Dimmed when this unit is disabled.
        let body = col()
            .key(format!("eq-body-{i}"))
            .w_full()
            .gap(space::MD)
            .child(preamp_row)
            .child(eq_card_headroom_row(i, auto_headroom, p))
            .child(crate::views::eq_graph::eq_graph(i, s, p, cx))
            .child(eq_band_editor(i, s, p, mobile));
        let body = if enabled {
            body
        } else {
            body.opacity(fx::DISABLED)
        };
        unit_card = unit_card.child(body);
    }
    if dragged {
        unit_card.opacity(0.4)
    } else {
        unit_card
    }
}

/// Height of the reorder grip (points), just the grip's own hit area, no longer a
/// slot-mapping unit (the drop target comes from the card under the pointer).
pub(crate) const DSP_ROW_H: f32 = 34.0;

/// The DSP-card index a [`Picked`](rune::Picked) element sits in, read off its key
/// path (cards are keyed `dsp-card-{i}`). `None` when the pick is outside any card,
/// e.g. the pointer is in a gap between cards or past the chain's edges.
pub(crate) fn dsp_card_index_from_pick(picked: &rune::Picked) -> Option<usize> {
    picked.path().split('/').find_map(|seg| {
        seg.strip_prefix("dsp-card-")
            .and_then(|n| n.parse::<usize>().ok())
    })
}

/// The key identifying the add-DSP menu (its open state + panel anchor).
pub(crate) const ADD_DSP_MENU: &str = "dsp-add";

/// The DSP-type choices the add menu offers. One entry (EQ) today, built as a
/// dropdown so more unit types slot in later without reworking the control.
pub(crate) fn dsp_type_options() -> Vec<(String, String)> {
    vec![("eq".to_string(), "EQ".to_string())]
}

/// The "+ Add DSP" control: opens the shared [`dropdown`] of DSP types
/// ([`add_dsp_menu`], mounted at the window root). (The dropdown is now light-dismiss,
/// an outside press / scroll / Escape closes it, so it behaves even anchored deep
/// in the settings scroll.)
/// One EQ card's "prevent clipping (auto headroom)" row: a label + caption + On/Off
/// toggle, folding a transparent pull-down into THIS card's preamp when on.
pub(crate) fn eq_card_headroom_row(i: usize, on: bool, p: &Palette) -> El {
    row()
        .key(format!("eq-headroom-row-{i}"))
        .w_full()
        .center_y()
        .gap(space::SM)
        .flex_wrap()
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(space::XXS)
                .child(
                    text(t!("settings.eqPreventClipping").to_string())
                        .font(type_::ITEM)
                        .color(p.fg),
                )
                .child(
                    text(t!("settings.eqPreventClippingDesc").to_string())
                        .font(type_::CAPTION)
                        .color(p.text_secondary)
                        .wrap(),
                ),
        )
        .child(eq_headroom_toggle(i, on, p))
}

/// The per-card "prevent clipping (auto headroom)" On/Off toggle for EQ card `i`.
pub(crate) fn eq_headroom_toggle(i: usize, on: bool, p: &Palette) -> El {
    el().key(format!("eq-headroom-toggle-{i}"))
        .role("button")
        .label(t!("settings.eqPreventClipping").to_string())
        .focusable(true)
        .padding(space::SM)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .fill(if on { p.primary } else { p.muted })
        .child(
            text(if on {
                t!("settings.on").to_string()
            } else {
                t!("settings.off").to_string()
            })
            .color(if on { p.bg } else { p.fg }),
        )
        .on_press(move |s: &mut State| set_eq_card_auto_headroom(s, i, !on))
}

pub(crate) fn add_dsp_control(p: &Palette) -> El {
    // A touch taller than a row chip (py SM vs XXS) so the add action reads as the
    // chain's primary control.
    text(t!("settings.addDsp").to_string())
        .font(type_::LABEL)
        .px(space::MD)
        .py(space::SM)
        .radius(radius::SM)
        .key(ADD_DSP_MENU)
        .role("button")
        .focusable(true)
        .cursor(Cursor::Pointer)
        .fill(p.primary.alpha(0.16))
        .color(p.primary)
        .on_press(move |st: &mut State| crate::toggle_dropdown(st, ADD_DSP_MENU))
}

/// The add-DSP dropdown panel, **mount at the window root** via
/// [`settings_overlays`]. Picking a type appends that unit (EQ today) and opens its
/// card; a trailing greyed "more DSP solutions coming soon" row teases what's next.
pub(crate) fn add_dsp_menu(p: &Palette) -> El {
    dropdown::panel(
        ADD_DSP_MENU,
        &dsp_type_options(),
        "",
        None,
        |st: &mut State, _id: &str| add_dsp_unit(st),
        Some(t!("settings.moreDspSoon").as_ref()),
        p,
    )
}

/// A compact label for a band's shape (editor type chip).
pub(crate) fn kind_chip_label(kind: BandKind) -> &'static str {
    match kind {
        BandKind::LowShelf => "Lo shelf",
        BandKind::Peaking => "Bell",
        BandKind::HighShelf => "Hi shelf",
        BandKind::LowCut => "Lo cut",
        BandKind::HighCut => "Hi cut",
        BandKind::Notch => "Notch",
    }
}

/// A stable string id for a band shape: the dropdown option id, round-tripping
/// through [`band_kind_from_id`].
pub(crate) fn band_kind_id(kind: BandKind) -> &'static str {
    match kind {
        BandKind::LowShelf => "lowshelf",
        BandKind::Peaking => "peaking",
        BandKind::HighShelf => "highshelf",
        BandKind::LowCut => "lowcut",
        BandKind::HighCut => "highcut",
        BandKind::Notch => "notch",
    }
}

/// Parse a [`band_kind_id`] back to its [`BandKind`].
pub(crate) fn band_kind_from_id(id: &str) -> Option<BandKind> {
    Some(match id {
        "lowshelf" => BandKind::LowShelf,
        "peaking" => BandKind::Peaking,
        "highshelf" => BandKind::HighShelf,
        "lowcut" => BandKind::LowCut,
        "highcut" => BandKind::HighCut,
        "notch" => BandKind::Notch,
        _ => return None,
    })
}

/// All band shapes as `(id, label)` choices for the type dropdown, in the same order
/// the click-cycle steps through them.
pub(crate) fn band_kind_options() -> Vec<(String, String)> {
    [
        BandKind::LowShelf,
        BandKind::Peaking,
        BandKind::HighShelf,
        BandKind::LowCut,
        BandKind::HighCut,
        BandKind::Notch,
    ]
    .into_iter()
    .map(|k| (band_kind_id(k).to_string(), kind_chip_label(k).to_string()))
    .collect()
}

/// If `key` is a band type-chip dropdown key (`eq-band-type-{unit}-{band}`), the
/// `(unit, band)` it targets.
pub(crate) fn parse_eq_band_type_key(key: &str) -> Option<(usize, usize)> {
    let (u, b) = key.strip_prefix("eq-band-type-")?.split_once('-')?;
    Some((u.parse().ok()?, b.parse().ok()?))
}

/// The shape-picker dropdown panel for whichever band type chip was right-clicked
/// (its key is the open dropdown), mounted on the settings overlay layer. `None`
/// when no band type chip is open. Picking a shape sets that band to it.
pub(crate) fn eq_band_kind_panel(s: &State, p: &Palette) -> Option<El> {
    let key = s.open_dropdown.as_deref()?;
    let (unit, band) = parse_eq_band_type_key(key)?;
    let selected = band_kind_id(unit_bands(s, unit).get(band)?.kind).to_string();
    Some(dropdown::panel(
        key,
        &band_kind_options(),
        &selected,
        None,
        move |st: &mut State, id: &str| {
            if let Some(kind) = band_kind_from_id(id) {
                set_eq_band_kind(st, unit, band, kind);
            }
        },
        None,
        p,
    ))
}

/// A small chip-style button for the editor rows.
pub(crate) fn chip_btn(
    key: String,
    label: String,
    fill: Color,
    fg: Color,
    on: impl Fn(&mut State) + 'static,
) -> El {
    text(label)
        .font(type_::LABEL)
        .px(space::SNUG)
        .py(space::XXS)
        .radius(radius::SM)
        .key(key)
        .role("button")
        .focusable(true)
        .cursor(Cursor::Pointer)
        .fill(fill)
        .color(fg)
        .on_press(move |st: &mut State| on(st))
}

/// A chip-style button that needs the transaction (e.g. to open a file dialog).
pub(crate) fn chip_btn_tx(
    key: String,
    label: String,
    p: &Palette,
    on: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    text(label)
        .font(type_::LABEL)
        .px(space::SNUG)
        .py(space::XXS)
        .radius(radius::SM)
        .key(key)
        .role("button")
        .focusable(true)
        .cursor(Cursor::Pointer)
        .fill(p.muted)
        .color(p.text_secondary)
        .on_press_tx(move |st: &mut State, tx: &mut Tx| on(st, tx))
}

/// Unit `unit`'s per-band editor: a header with the band count + Import / Export /
/// Add buttons, then a row per band to retype / nudge gain & Q / bypass / remove
/// it. The table shows directly (the card's own expand is the one level of
/// collapse, there is no inner "Bands" toggle).
pub(crate) fn eq_band_editor(unit: usize, s: &State, p: &Palette, mobile: bool) -> El {
    let n = unit_bands(s, unit).len();
    let bands_open = s.eq_bands_expanded.get(unit).copied().unwrap_or(true);
    let count = row()
        .center_y()
        .gap(space::XXS)
        .child(expand_chevron(
            bands_open,
            format!("eq-bands-expand-{unit}"),
            p,
            move |st| toggle_eq_bands_expanded(st, unit),
        ))
        .child(text(format!("Bands ({n})")).font(type_::LABEL).color(p.fg));
    let can_add = n < soul_player_host::MAX_BANDS;
    let add = chip_btn(
        format!("eq-add-band-{unit}"),
        // Shorter label on a phone-width pane so the three-button toolbar fits one line
        // under the "Bands (n)" heading instead of the last chip spilling the card edge.
        if mobile { "+ Add" } else { "+ Add band" }.into(),
        if can_add {
            p.primary.alpha(0.16)
        } else {
            p.muted
        },
        if can_add { p.primary } else { p.text_secondary },
        move |st| {
            // Add a bell in the mid-band (1 kHz, flat), the user then drags it.
            add_eq_band(st, unit, 1000.0, 0.0);
        },
    );
    // Import / export AutoEQ (Equalizer-APO ParametricEQ) profiles via a native
    // file dialog, load headphone-correction profiles or share presets. Each acts
    // on THIS card's unit.
    let import = chip_btn_tx(
        format!("eq-import-{unit}"),
        "Import".into(),
        p,
        move |_s, tx| {
            tx.open_file(
                FileDialogOptions {
                    title: "Import EQ profile".into(),
                    ..Default::default()
                }
                .filter("ParametricEQ (*.txt)", &["txt"]),
                move |s: &mut State, result, _tx| {
                    if let Ok(Some(path)) = result {
                        import_eq(s, unit, &path);
                    }
                },
            );
        },
    );
    let export = chip_btn_tx(
        format!("eq-export-{unit}"),
        "Export".into(),
        p,
        move |_s, tx| {
            tx.save_file(
                FileDialogOptions {
                    title: "Export EQ profile".into(),
                    file_name: Some("ParametricEQ.txt".into()),
                    ..Default::default()
                }
                .filter("ParametricEQ (*.txt)", &["txt"]),
                move |s: &mut State, result, _tx| {
                    if let Ok(Some(path)) = result {
                        export_eq(s, unit, &path);
                    }
                },
            );
        },
    );
    // Keep the "Bands (n)" label a readable min width and grow it to fill; group the
    // three toolbar buttons so, when the card is too narrow for all of them on one line
    // (a phone-width pane), `flex_wrap` drops the WHOLE group to its own line below the
    // label instead of clipping "+ Add band" off the right edge. The inner group wraps
    // too, as a last resort if even the three buttons do not fit a very narrow pane.
    let header = row()
        .w_full()
        .gap(space::SM)
        .items_center()
        .flex_wrap()
        .child(count.grow(1.0).min_w(90.0))
        .child(
            row()
                .gap(space::SM)
                .items_center()
                .flex_wrap()
                .child(import)
                .child(export)
                .child(add),
        );
    let mut editor = col()
        .key(format!("eq-editor-{unit}"))
        .w_full()
        .gap(space::SM)
        .child(header);
    if bands_open {
        let mut list = col().w_full().gap(space::XS);
        for i in 0..n {
            list = list.child(eq_band_row(unit, i, s, p, mobile));
        }
        editor = editor.child(list);
    }
    editor
}

/// The key-slug for a band number's column (keeps the test keys stable).
pub(crate) fn field_slug(field: NumField) -> &'static str {
    match field {
        NumField::Freq => "freq",
        NumField::Gain => "gain",
        NumField::Q => "q",
    }
}

/// An Ableton-style number box for unit `unit`'s band `i` `field`: the value `num`
/// drawn mono + right-aligned in a fixed `num_w` column (so a column's decimals line
/// up), with an optional `suffix` label to its right. Drag it vertically or scroll on
/// it to change the value; double-click to type one. While that number is being
/// typed, the box becomes an inline text field bound to the shared edit buffer.
#[allow(clippy::too_many_arguments)]
pub(crate) fn num_field(
    unit: usize,
    i: usize,
    field: NumField,
    num: String,
    suffix: &str,
    num_w: f32,
    s: &State,
    p: &Palette,
) -> El {
    let key = format!("eq-num-{}-{unit}-{i}", field_slug(field));
    let editing = s.eq_edit == Some((unit, i, field));
    // Frequency reads as a secondary value; gain and Q are primary foreground.
    let color = match field {
        NumField::Freq => p.text_secondary,
        NumField::Gain | NumField::Q => p.fg,
    };
    let value: El = if editing {
        text_input(&s.eq_edit_buf, type_::CAPTION.mono())
            .key(key)
            .single_line()
            // Right-align the field so the digits sit exactly where the static value
            // did, no horizontal jump when the box opens for editing.
            .align(Align::End)
            .w(num_w)
            .px(space::XXS)
            .radius(radius::SM)
            .fill(p.primary.alpha(0.16))
            .color(p.fg)
            .on_edit(|st: &mut State| &mut st.eq_edit_buf)
            .on_submit(|st: &mut State, _tx| commit_eq_edit(st))
    } else {
        text(num)
            .font(type_::CAPTION.mono())
            .color(color)
            .align(Align::End)
            .w(num_w)
            .px(space::XXS)
            .radius(radius::SM)
            .key(key)
            .role("button")
            .focusable(true)
            .cursor(Cursor::ResizeRow)
            .on_double_press(move |st: &mut State| eq_edit_start(st, unit, i, field))
            .on_drag(move |st: &mut State, d: &mut Drag, _tx| match d.phase {
                Phase::Down => {
                    // Clicking a value arms this card, so its wheel gestures adjust.
                    crate::arm_dsp_card(st, unit);
                    eq_num_drag_start(st, unit, i, field);
                }
                Phase::Move => eq_num_drag_move(st, d.dy),
                Phase::Up => eq_num_drag_end(st),
            })
            .on_wheel(move |st: &mut State, ev: WheelEvent, _tx| {
                // Only an armed card's number boxes take the wheel; otherwise let it
                // scroll the page, so scrolling past the band table never nudges a value.
                if !crate::dsp_card_armed(st, unit) {
                    return false;
                }
                // Windows turns Shift+wheel into a HORIZONTAL wheel: the delta then
                // arrives in `dx` with `dy == 0`, so read whichever axis carries it
                // (otherwise Shift+scroll, the fine-tune gesture, does nothing).
                // Then mirror the volume wheel: ignore trackpad coasting, step once
                // per detent, and accumulate a trackpad's fine `precise` deltas so a
                // slow scroll still steps in BOTH directions. Negative delta = scroll
                // up = raise the value; Shift fine-tunes.
                let raw = if ev.dy != 0.0 { ev.dy } else { ev.dx };
                if ev.momentum || raw == 0.0 {
                    return true;
                }
                let fine = ev.mods.shift;
                if ev.precise {
                    st.eq_wheel_accum += raw;
                    let steps = (st.eq_wheel_accum / WHEEL_NOTCH_PX).trunc();
                    st.eq_wheel_accum -= steps * WHEEL_NOTCH_PX;
                    let up = steps < 0.0;
                    let count = (steps.abs() as i32).min(8); // guard a giant delta
                    for _ in 0..count {
                        eq_num_scroll(st, unit, i, field, up, fine);
                    }
                } else {
                    st.eq_wheel_accum = 0.0; // a real detent drops any partial travel
                    eq_num_scroll(st, unit, i, field, raw < 0.0, fine);
                }
                true
            })
    };
    let mut cell = row().center_y().gap(space::XXS).child(value);
    if !suffix.is_empty() {
        cell = cell.child(
            text(suffix.to_string())
                .font(type_::CAPTION)
                .color(p.text_secondary)
                .w(24.0),
        );
    }
    cell
}

/// One editor row: type chip · frequency · gain · Q · bypass · remove. The three
/// numbers are Ableton-style boxes (drag / scroll / double-click to type), mono and
/// right-aligned so each column's decimals line up.
pub(crate) fn eq_band_row(unit: usize, i: usize, s: &State, p: &Palette, mobile: bool) -> El {
    let band = unit_bands(s, unit)[i];
    let gains = band.kind.uses_gain();
    // Frequency: whole Hz under 1 kHz, one-decimal kHz above.
    let (freq_num, freq_unit) = if band.freq >= 1000.0 {
        (format!("{:.1}", band.freq / 1000.0), "kHz")
    } else {
        (format!("{:.0}", band.freq), "Hz")
    };
    // Narrower number columns on a phone-width pane so freq + gain + Q fit the nested
    // card on one line (the desktop widths spill the Q box past the card edge at 320px).
    let freq = num_field(
        unit,
        i,
        NumField::Freq,
        freq_num,
        freq_unit,
        if mobile { 34.0 } else { 40.0 },
        s,
        p,
    );
    // Gain: an editable box for shapes that use gain; a static dash (same column
    // metrics) for the cuts / notch that don't.
    let gain = if gains {
        num_field(
            unit,
            i,
            NumField::Gain,
            format!("{:+.1}", band.gain_db),
            "dB",
            if mobile { 40.0 } else { 46.0 },
            s,
            p,
        )
    } else {
        row()
            .center_y()
            .gap(space::XXS)
            .child(
                text("—".to_string())
                    .font(type_::CAPTION.mono())
                    .color(p.muted)
                    .align(Align::End)
                    .px(space::XXS)
                    .w(46.0),
            )
            .child(
                text("dB".to_string())
                    .font(type_::CAPTION)
                    .color(p.muted)
                    .w(24.0),
            )
    };
    let q = row()
        .center_y()
        .gap(space::XXS)
        .child(
            text("Q".to_string())
                .font(type_::CAPTION)
                .color(p.text_secondary),
        )
        .child(num_field(
            unit,
            i,
            NumField::Q,
            format!("{:.2}", band.q),
            "",
            if mobile { 36.0 } else { 44.0 },
            s,
            p,
        ));
    let (en_fill, en_fg) = if band.enabled {
        (p.primary.alpha(0.16), p.primary)
    } else {
        (p.muted, p.text_secondary)
    };
    let enabled = band.enabled;
    // Shape chip: left-click cycles to the next shape (quick tweak); right-click opens
    // a dropdown of ALL shapes to pick one directly (anchored to this chip's key, panel
    // mounted via `eq_band_kind_panel` on the overlay layer).
    let type_chip = text(kind_chip_label(band.kind).to_string())
        .font(type_::LABEL)
        .px(space::SNUG)
        .py(space::XXS)
        .radius(radius::SM)
        .key(format!("eq-band-type-{unit}-{i}"))
        .role("button")
        .focusable(true)
        .cursor(Cursor::Pointer)
        .fill(p.muted)
        .color(p.fg)
        .on_press(move |st: &mut State| cycle_eq_band_kind(st, unit, i))
        .on_secondary_press(
            move |st: &mut State, _press: rune::PointerPress, _tx: &mut Tx| {
                crate::toggle_dropdown(st, &format!("eq-band-type-{unit}-{i}"));
            },
        );
    let enable = chip_btn(
        format!("eq-band-en-{unit}-{i}"),
        if enabled { "On" } else { "Off" }.into(),
        en_fill,
        en_fg,
        move |st| set_eq_band_enabled(st, unit, i, !enabled),
    );
    let remove = chip_btn(
        format!("eq-band-rm-{unit}-{i}"),
        "✕".into(),
        p.muted,
        p.text_secondary,
        move |st| remove_eq_band(st, unit, i),
    );
    if mobile {
        // Narrow: the type chip + On/remove controls sit on the first line, the three
        // number fields on a second line, so the row never wraps mid-control (the
        // old flex_wrap orphaned On/✕ onto their own line).
        col()
            .key(format!("eq-band-row-{unit}-{i}"))
            .w_full()
            .gap(space::XS)
            .child(
                row()
                    .w_full()
                    .center_y()
                    .gap(space::SM)
                    .child(row().grow(1.0).min_w(0.0).child(type_chip))
                    .child(enable)
                    .child(remove),
            )
            .child(
                row()
                    .w_full()
                    .center_y()
                    // Tight gap so the three number columns clear the nested card at 320px.
                    .gap(space::XS)
                    .child(freq)
                    .child(gain)
                    .child(q),
            )
    } else {
        row()
            .key(format!("eq-band-row-{unit}-{i}"))
            .w_full()
            .center_y()
            .gap(space::SM)
            // Wrap the trailing controls onto a second line when the card is too narrow
            // for the whole row rather than overflowing it.
            .flex_wrap()
            // Fixed-width type column so the row doesn't reshuffle when the shape
            // label changes width (e.g. "Bell" → "Hi shelf").
            .child(row().w(84.0).center_y().child(type_chip))
            .child(freq)
            .child(gain)
            .child(q)
            .child(el().grow(1.0))
            .child(enable)
            .child(remove)
    }
}

/// ReplayGain: a single On/Off toggle. "On" normalizes loudness automatically,
/// album gain on album playback (so a record's inter-track dynamics are preserved)
/// and track gain on shuffle, to the -18 LUFS ReplayGain 2.0 reference, with
/// transparent peak-based clip prevention (no limiter). There is no track/album or
/// preamp control: loudness normalization is simply on or off.
pub(crate) fn replaygain_card(s: &State, p: &Palette) -> El {
    let on = s.replaygain_mode != ReplayGainMode::Off;
    // Accent dot when normalizing (a processing stage), else a clean primary dot,
    // the same Roon-style semantic as the signal-path flow.
    let dot = if on { p.accent } else { p.primary };
    card("sp-stage-replaygain", p)
        .child(stage_header(
            dot,
            &icons::VOLUME,
            t!("settings.replayGain").to_string(),
            None,
            None,
            false,
            p,
        ))
        .child(switch_row(
            "rg",
            t!("settings.rgNormalize").to_string(),
            t!("settings.rgNormalizeDesc").to_string(),
            on,
            true,
            crate::toggle_replaygain,
            p,
        ))
}

/// A quiet, bordered action button for the About card (`p.bg` fill against the
/// card's `p.card` so it reads as a secondary action beside the primary update
/// button), with a leading glyph.
pub(crate) fn support_button(
    key: &'static str,
    label: String,
    glyph: &'static Icon,
    p: &Palette,
) -> El {
    el().key(key)
        .role("button")
        .label(label.clone())
        .focusable(true)
        .padding(space::MD)
        .radius(radius::MD)
        .fill(p.bg)
        .border(1.0, p.border)
        .center()
        .cursor(Cursor::Pointer)
        .child(
            row()
                .gap(space::SM)
                .center_y()
                .child(icon(glyph, 16.0).color(p.fg))
                .child(text(label).color(p.fg)),
        )
}
