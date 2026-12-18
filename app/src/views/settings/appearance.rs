//! Appearance settings: the Day/Night theme section, the theme-editor overlay,
//! the colour swatches, and the appearance/behavior/navigation/language cards.

use super::*;

pub(crate) fn swatch(c: Color, border: Color) -> El {
    el().w(16.0)
        .h(16.0)
        .radius(radius::XS)
        .fill(c)
        .border(1.0, border)
}

/// Six representative swatches for a palette: bg, card, primary, accent, fg, danger.
pub(crate) fn theme_swatches(pal: &Palette) -> El {
    row()
        .gap(space::XXS)
        .child(swatch(pal.bg, pal.border))
        .child(swatch(pal.card, pal.border))
        .child(swatch(pal.primary, pal.border))
        .child(swatch(pal.accent, pal.border))
        .child(swatch(pal.fg, pal.border))
        .child(swatch(pal.danger, pal.border))
}

/// A subtle ghost icon button for a theme card's actions (no fill; a hover wash).
/// Lives inside the clickable card, so its own press handles the action while the
/// card keeps select-on-press elsewhere.
pub(crate) fn theme_card_icon(
    key: String,
    glyph: &'static Icon,
    a11y: String,
    p: &Palette,
    on: impl Fn(&mut State) + 'static,
) -> El {
    el().key(key)
        .role("button")
        .label(a11y)
        .focusable(true)
        .padding(space::XS)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .hover(p.fg.alpha(fx::HOVER))
        .child(icon(glyph, 15.0).color(p.text_secondary))
        .on_press(move |st: &mut State| on(st))
}

/// Ghost icon button that opens a file dialog (a card's Export).
pub(crate) fn theme_card_icon_tx(
    key: String,
    glyph: &'static Icon,
    a11y: String,
    p: &Palette,
    on: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    el().key(key)
        .role("button")
        .label(a11y)
        .focusable(true)
        .padding(space::XS)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .hover(p.fg.alpha(fx::HOVER))
        .child(icon(glyph, 15.0).color(p.text_secondary))
        .on_press_tx(move |st: &mut State, tx: &mut Tx| on(st, tx))
}

/// One selectable theme tile: a header row (name + optional action icons) over a
/// swatch preview, a primary ring when active. Clicking the tile applies the
/// theme; the action icons handle their own press.
pub(crate) fn theme_card(
    id: &str,
    name: String,
    preview: El,
    active: bool,
    actions: Option<El>,
    p: &Palette,
) -> El {
    let id = id.to_string();
    let mut header = row().center_y().gap(space::XS).child(
        text(name.clone())
            .font(type_::ITEM)
            .color(p.fg)
            .grow(1.0)
            .truncate(),
    );
    if let Some(a) = actions {
        header = header.child(a);
    }
    col()
        .key(format!("theme-card-{id}"))
        .role("option")
        .label(name)
        .focusable(true)
        .gap(space::SM)
        .padding(space::MD)
        .radius(radius::MD)
        .cursor(Cursor::Pointer)
        .fill(p.muted)
        .border(2.0, if active { p.primary } else { p.border })
        .child(header)
        .child(preview)
        .on_press(move |s: &mut State| set_active_theme(s, id.clone()))
}

/// A small text-chip button that mutates state (used for the delete confirm,
/// where words are clearer than an icon).
pub(crate) fn theme_chip(
    key: String,
    label: String,
    p: &Palette,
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
        .fill(p.muted)
        .color(p.text_secondary)
        .on_press(move |st: &mut State| on(st))
}

/// An icon + label button that opens a file dialog (New, Import).
pub(crate) fn theme_icon_btn_tx(
    key: String,
    glyph: &'static Icon,
    label: String,
    p: &Palette,
    on: impl Fn(&mut State, &mut Tx) + 'static,
) -> El {
    row()
        .key(key)
        .role("button")
        .label(label.clone())
        .focusable(true)
        .center_y()
        .gap(space::XS)
        .px(space::SM)
        .py(space::XS)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .fill(p.muted)
        .child(icon(glyph, 16.0).color(p.text_secondary))
        .child(text(label).font(type_::LABEL).color(p.text_secondary))
        .on_press_tx(move |s: &mut State, tx: &mut Tx| on(s, tx))
}

/// The localized label for colour token `i` (0..13, in `theme::TOKEN_NAMES` order).
pub(crate) fn token_label(i: usize) -> String {
    match i {
        0 => t!("settings.themeTokenBg"),
        1 => t!("settings.themeTokenFg"),
        2 => t!("settings.themeTokenCard"),
        3 => t!("settings.themeTokenPrimary"),
        4 => t!("settings.themeTokenAccent"),
        5 => t!("settings.themeTokenMuted"),
        6 => t!("settings.themeTokenBorder"),
        7 => t!("settings.themeTokenTextSecondary"),
        8 => t!("settings.themeTokenOnline"),
        9 => t!("settings.themeTokenWarning"),
        10 => t!("settings.themeTokenDanger"),
        11 => t!("settings.themeTokenFormatLossless"),
        _ => t!("settings.themeTokenFormatDsd"),
    }
    .to_string()
}

/// A plain-language name for contrast `pair` (index into `theme::CONTRAST_PAIRS`),
/// e.g. "Text on the background". Shared by the picker's live readout and the
/// editor's warnings, so neither ever shows a raw `fg/bg` token pair.
pub(crate) fn contrast_pair_desc(pair: usize) -> String {
    match pair {
        0 => t!("settings.themePairFgBg"),
        1 => t!("settings.themePairFgCard"),
        2 => t!("settings.themePairBgPrimary"),
        3 => t!("settings.themePairSecondaryBg"),
        4 => t!("settings.themePairSecondaryCard"),
        5 => t!("settings.themePairAccentBg"),
        6 => t!("settings.themePairOnlineBg"),
        7 => t!("settings.themePairWarningBg"),
        _ => t!("settings.themePairDangerBg"),
    }
    .to_string()
}

/// The plain-language verdict + colour for a WCAG ratio: easy to read (meets AA,
/// green), large text only (meets AA for large text, amber, soft pairs), or hard
/// to read (red). A critical pair never gets the amber middle grade.
pub(crate) fn contrast_verdict(ratio: f32, critical: bool, p: &Palette) -> (Color, String) {
    if ratio >= crate::theme::AA_CONTRAST {
        (p.online, t!("settings.themeContrastEasy").to_string())
    } else if !critical && ratio >= crate::theme::AA_LARGE_CONTRAST {
        (p.warning, t!("settings.themeContrastLarge").to_string())
    } else {
        (p.danger, t!("settings.themeContrastHard").to_string())
    }
}

/// A human, localized sentence for a theme validation issue (import or editor),
/// never a raw token or ratio jargon.
pub(crate) fn theme_issue_text(issue: &crate::theme::ThemeIssue) -> String {
    use crate::theme::ThemeIssue as I;
    match issue {
        I::Contrast {
            pair,
            ratio,
            critical,
        } => {
            let what = contrast_pair_desc(*pair);
            let ratio = format!("{ratio:.1}");
            if *critical {
                t!("settings.themeIssueContrastBad", what => what, ratio => ratio)
            } else {
                t!("settings.themeIssueContrastLow", what => what, ratio => ratio)
            }
            .to_string()
        }
        I::BadColor { token } => {
            t!("settings.themeIssueBadColor", name => token_label(*token)).to_string()
        }
        I::ReservedName => t!("settings.themeIssueReserved").to_string(),
        I::BadId => t!("settings.themeIssueBadId").to_string(),
        I::EmptyName => t!("settings.themeIssueNoName").to_string(),
        I::VersionTooNew => t!("settings.themeIssueVersion").to_string(),
        I::NotJson => t!("settings.themeIssueNotJson").to_string(),
        I::Unreadable => t!("settings.themeIssueUnreadable").to_string(),
    }
}

/// A selectable theme card with its actions in the header. A custom theme can be
/// edited in place, exported, and deleted; a built-in can only be Duplicated (into
/// an editable custom) and exported. The actions handle their own press so they
/// don't fight the card's select-on-press. `system_dark` seeds a built-in's
/// resolved colours when it is duplicated.
pub(crate) fn theme_card_with_actions(
    spec: &crate::theme::ThemeSpec,
    display_name: String,
    is_custom: bool,
    s: &State,
    p: &Palette,
    system_dark: bool,
) -> El {
    let pal = Palette::from(spec);
    let confirming = is_custom && s.theme_delete_confirm.as_deref() == Some(spec.id.as_str());
    let actions = if confirming {
        let id = spec.id.clone();
        row()
            .gap(space::XS)
            .child(theme_chip(
                format!("theme-delete-confirm-{}", spec.id),
                t!("settings.themeDeleteConfirm").to_string(),
                p,
                move |st| crate::delete_custom_theme(st, &id),
            ))
            .child(theme_chip(
                format!("theme-delete-cancel-{}", spec.id),
                t!("settings.cancel").to_string(),
                p,
                crate::cancel_delete_theme,
            ))
    } else {
        let edit_id = spec.id.clone();
        // A custom theme is edited in place (its own JSON, hot-reloaded on save).
        // A built-in can't be changed, so it is Duplicated into a new custom
        // instead: Edit never silently spawns a copy, Duplicate clearly does.
        let edit = if is_custom {
            theme_card_icon(
                format!("theme-edit-{}", spec.id),
                &icons::PENCIL,
                t!("settings.themeEdit").to_string(),
                p,
                move |st| crate::open_theme_editor_edit(st, &edit_id),
            )
        } else {
            theme_card_icon(
                format!("theme-duplicate-{}", spec.id),
                &icons::COPY,
                t!("settings.themeDuplicate").to_string(),
                p,
                move |st| crate::open_theme_editor_fork(st, &edit_id, system_dark),
            )
        };
        let spec_for_export = spec.clone();
        let export = theme_card_icon_tx(
            format!("theme-export-{}", spec.id),
            &icons::DOWNLOAD,
            t!("settings.themeExport").to_string(),
            p,
            move |_s, tx| {
                let spec = spec_for_export.clone();
                let file_name = format!("{}.json", spec.id);
                tx.save_file(
                    FileDialogOptions {
                        title: t!("settings.themeExport").to_string(),
                        file_name: Some(file_name),
                        ..Default::default()
                    }
                    .filter("Theme (*.json)", &["json"]),
                    move |_s: &mut State, result, _tx| {
                        if let Ok(Some(path)) = result {
                            crate::export_theme_file(&spec, &path);
                        }
                    },
                );
            },
        );
        let mut r = row().gap(space::NONE).child(edit).child(export);
        if is_custom {
            let del_id = spec.id.clone();
            r = r.child(theme_card_icon(
                format!("theme-delete-{}", spec.id),
                &icons::TRASH,
                t!("settings.themeDelete").to_string(),
                p,
                move |st| crate::ask_delete_theme(st, del_id.clone()),
            ));
        }
        r
    };
    theme_card(
        &spec.id,
        display_name,
        theme_swatches(&pal),
        s.active_theme == spec.id,
        Some(actions),
        p,
    )
}

/// The theme-import button (icon + label): opens a file picker, then validates
/// and applies the chosen JSON theme.
pub(crate) fn theme_import_button(p: &Palette) -> El {
    theme_icon_btn_tx(
        "theme-import".into(),
        &icons::UPLOAD,
        t!("settings.themeImport").to_string(),
        p,
        move |_s, tx| {
            tx.open_file(
                FileDialogOptions {
                    title: t!("settings.themeImport").to_string(),
                    ..Default::default()
                }
                .filter("Theme (*.json)", &["json"]),
                move |s: &mut State, result, _tx| {
                    if let Ok(Some(path)) = result {
                        crate::import_theme_file(s, &path);
                    }
                },
            );
        },
    )
}

/// The import outcome banner: errors in danger, warnings in the warning hue.
pub(crate) fn theme_feedback_banner(s: &State, p: &Palette) -> Option<El> {
    let fb = s.theme_feedback.as_ref()?;
    if fb.errors.is_empty() && fb.warnings.is_empty() {
        return None;
    }
    let mut col = col().key("theme-feedback").gap(space::XXS);
    for e in &fb.errors {
        col = col.child(
            text(theme_issue_text(e))
                .font(type_::CAPTION)
                .color(p.danger)
                .wrap(),
        );
    }
    for w in &fb.warnings {
        col = col.child(
            text(theme_issue_text(w))
                .font(type_::CAPTION)
                .color(p.warning)
                .wrap(),
        );
    }
    Some(col)
}

/// The Appearance theme picker: System (follows the OS), the built-in Day and
/// Night, then any custom themes, plus an Import button. Selecting one applies
/// it live; a custom theme can be exported or deleted.
pub(crate) fn theme_grid(s: &State, p: &Palette, system_dark: bool) -> El {
    let day = crate::theme::day();
    let night = crate::theme::night();
    // System previews both the Day and Night it switches between.
    let system_preview = row()
        .gap(space::XXS)
        .child(swatch(day.bg, day.border))
        .child(swatch(day.primary, day.border))
        .child(swatch(night.bg, night.border))
        .child(swatch(night.primary, night.border));
    let mut grid = row().gap(space::SM).flex_wrap();
    grid = grid.child(theme_card(
        "system",
        t!("settings.themeSystem").to_string(),
        system_preview,
        s.active_theme == "system",
        None,
        p,
    ));
    for spec in crate::theme::builtin_specs() {
        let name = match spec.id.as_str() {
            "day" => t!("settings.themeDay").to_string(),
            "night" => t!("settings.themeNight").to_string(),
            "spruce" => t!("settings.themeSpruce").to_string(),
            _ => spec.name.clone(),
        };
        grid = grid.child(theme_card_with_actions(
            &spec,
            name,
            false,
            s,
            p,
            system_dark,
        ));
    }
    for spec in &s.custom_themes {
        grid = grid.child(theme_card_with_actions(
            spec,
            spec.name.clone(),
            true,
            s,
            p,
            system_dark,
        ));
    }
    let new_button = theme_icon_btn_tx(
        "theme-new".into(),
        &icons::PLUS,
        t!("settings.themeNew").to_string(),
        p,
        move |s: &mut State, _tx| crate::open_theme_editor_new(s, system_dark),
    );
    let mut out = col().gap(space::MD).child(grid).child(
        row()
            .gap(space::SM)
            .flex_wrap()
            .child(new_button)
            .child(theme_import_button(p)),
    );
    if let Some(banner) = theme_feedback_banner(s, p) {
        out = out.child(banner);
    }
    out
}

/// The Appearance tab's theme section, as its own card: a heading over the
/// picker grid and the New / Import actions.
pub(crate) fn theme_section_card(s: &State, p: &Palette, system_dark: bool) -> El {
    card("theme", p)
        .child(heading(
            t!("settings.theme").to_string(),
            t!("settings.themeChooseDesc").to_string(),
            p,
        ))
        .child(theme_grid(s, p, system_dark))
}

/// A rune [`Color`] from a `#rrggbb` string, falling back to `muted` if it does
/// not parse (so a mid-edit value never crashes a swatch).
pub(crate) fn color_or(hex: &str, fallback: Color) -> Color {
    rune::color::hex(hex).unwrap_or(fallback)
}

/// A rune [`Color`] from an HSV triple (via the theme crate's `hsv_to_hex`), for
/// the picker's gradient tracks and pure-hue backdrop.
pub(crate) fn hsv_color(hsv: [f32; 3]) -> Color {
    rune::color::hex(&crate::theme::hsv_to_hex(hsv)).unwrap_or(Color::BLACK)
}

/// A draggable picker handle: a white ring (with a faint dark outline for
/// visibility on light colours) centred on the point `(x, y)`.
pub(crate) fn picker_handle(x: f32, y: f32, size: f32) -> El {
    el().absolute(x, y)
        .w(size)
        .h(size)
        .radius(radius::FULL)
        .border(2.0, Color::WHITE)
        .shadow(0.0, 3.0, Color::BLACK.alpha(0.55))
}

/// One editable token row in the theme editor: a prominent swatch and the hex
/// value, both opening the colour picker for that token. The selected row is
/// washed in the primary tint. Keys keep the raw token name (stable across
/// locales): `theme-editor-swatch-bg`, `theme-editor-color-bg`.
pub(crate) fn theme_token_row(
    i: usize,
    draft: &crate::theme::ThemeSpec,
    s: &State,
    p: &Palette,
) -> El {
    let raw = crate::theme::TOKEN_NAMES[i];
    let label = token_label(i);
    let hex = draft.colors.get(i);
    let valid = crate::theme::parse_hex6(hex).is_some();
    let sw_color = color_or(hex, p.muted);
    let selected = s.theme_edit_token == Some(i);

    let swatch_btn = el()
        .key(format!("theme-editor-swatch-{raw}"))
        .role("button")
        .label(label.clone())
        .focusable(true)
        .w(26.0)
        .h(26.0)
        .radius(radius::SM)
        .fill(sw_color)
        .border(
            if selected { 2.0 } else { 1.0 },
            if selected { p.primary } else { p.border },
        )
        .cursor(Cursor::Pointer)
        .on_press(move |st: &mut State| crate::theme_edit_token_start(st, i));

    // The whole row is the click target; the picker opens in the preview pane.
    row()
        .key(format!("theme-editor-row-{raw}"))
        .role("button")
        .label(label.clone())
        .focusable(true)
        .w_full()
        .center_y()
        .gap(space::SM)
        .px(space::XS)
        .py(space::XS)
        .radius(radius::SM)
        .fill(if selected {
            p.primary.alpha(fx::SELECTED)
        } else {
            Color::TRANSPARENT
        })
        .hover(p.fg.alpha(fx::HOVER))
        .cursor(Cursor::Pointer)
        .child(swatch_btn)
        .child(
            text(label)
                .font(type_::BODY)
                .color(p.fg)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        )
        .child(
            text(hex.to_string())
                .font(type_::CAPTION.mono())
                .color(if valid { p.text_secondary } else { p.danger })
                .key(format!("theme-editor-color-{raw}"))
                .label(token_label(i)),
        )
        .on_press(move |st: &mut State| crate::theme_edit_token_start(st, i))
}

/// The colour picker, shown in the editor's right pane while a token is selected:
/// a 2D saturation/value field, a rainbow hue bar, the hex entry, and the live
/// WCAG contrast of this colour against the surfaces it must stay readable on.
pub(crate) fn theme_color_picker(
    i: usize,
    draft: &crate::theme::ThemeSpec,
    s: &State,
    p: &Palette,
    cx: &Cx<State>,
) -> El {
    let raw = crate::theme::TOKEN_NAMES[i];
    let label = token_label(i);
    let hex = draft.colors.get(i).to_string();
    let valid = crate::theme::parse_hex6(&hex).is_some();
    let hsv = s
        .theme_edit_hsv
        .or_else(|| crate::theme::hex_to_hsv(&hex))
        .unwrap_or([0.0, 0.0, 0.0]);
    let [h, sat, val] = hsv;
    let cur = color_or(&hex, p.muted);

    // --- Saturation / value field (2D drag). Base is the pure hue; a white
    // left-to-right wash sets saturation, a black top-to-bottom wash sets value.
    let sv_key = format!("theme-picker-sv-{raw}");
    let sv_wh = cx.layout_size(&sv_key).unwrap_or([248.0, 150.0]);
    let (sv_w, sv_h) = (sv_wh[0], sv_wh[1]);
    let hsize = 14.0;
    let sv_hx = (sat * sv_w - hsize / 2.0).clamp(-hsize / 2.0, sv_w - hsize / 2.0);
    let sv_hy = ((1.0 - val) * sv_h - hsize / 2.0).clamp(-hsize / 2.0, sv_h - hsize / 2.0);
    let sv = el()
        .key(sv_key)
        .role("slider")
        .label(t!("settings.themePickerSatVal").to_string())
        .focusable(true)
        .w_full()
        .h(150.0)
        .radius(radius::SM)
        .fill(hsv_color([h, 1.0, 1.0]))
        .border(1.0, p.border)
        .cursor(Cursor::Crosshair)
        .child(
            el().absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .radius(radius::SM)
                .linear_gradient(90.0, [(0.0, Color::WHITE), (1.0, Color::WHITE.alpha(0.0))]),
        )
        .child(
            el().absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .radius(radius::SM)
                .linear_gradient(180.0, [(0.0, Color::BLACK.alpha(0.0)), (1.0, Color::BLACK)]),
        )
        .child(picker_handle(sv_hx, sv_hy, hsize))
        .on_drag(move |st: &mut State, d: &mut Drag, tx: &mut Tx| {
            if d.phase == Phase::Up && d.cancelled() {
                return;
            }
            let sat = (d.x / d.w.max(1.0)).clamp(0.0, 1.0);
            let val = (1.0 - d.y / d.h.max(1.0)).clamp(0.0, 1.0);
            crate::theme_picker_set_sv(st, sat, val);
            tx.instant();
        });

    // --- Hue bar (1D drag), a full-spectrum rainbow track.
    let hue_key = format!("theme-picker-hue-{raw}");
    let hue_w = cx.layout_size(&hue_key).map_or(248.0, |wh| wh[0]);
    let hue_hx = (h / 360.0 * hue_w - hsize / 2.0).clamp(-hsize / 2.0, hue_w - hsize / 2.0);
    let rainbow = [
        (0.0, hsv_color([0.0, 1.0, 1.0])),
        (1.0 / 6.0, hsv_color([60.0, 1.0, 1.0])),
        (2.0 / 6.0, hsv_color([120.0, 1.0, 1.0])),
        (3.0 / 6.0, hsv_color([180.0, 1.0, 1.0])),
        (4.0 / 6.0, hsv_color([240.0, 1.0, 1.0])),
        (5.0 / 6.0, hsv_color([300.0, 1.0, 1.0])),
        (1.0, hsv_color([0.0, 1.0, 1.0])),
    ];
    let hue = el()
        .key(hue_key)
        .role("slider")
        .label(t!("settings.themePickerHue").to_string())
        .focusable(true)
        .w_full()
        .h(16.0)
        .radius(radius::FULL)
        .linear_gradient(90.0, rainbow)
        .border(1.0, p.border)
        .cursor(Cursor::ResizeColumn)
        .child(picker_handle(hue_hx, 1.0, hsize))
        .on_drag(move |st: &mut State, d: &mut Drag, tx: &mut Tx| {
            if d.phase == Phase::Up && d.cancelled() {
                return;
            }
            let hue = (d.x / d.w.max(1.0)).clamp(0.0, 1.0) * 360.0;
            crate::theme_picker_set_hue(st, hue);
            tx.instant();
        });

    // --- Hex entry: a live swatch + the editable #rrggbb field.
    let hex_input = text_input(&s.theme_edit_buf, type_::BODY.mono())
        .key(format!("theme-editor-color-input-{raw}"))
        .label(label.clone())
        .single_line()
        .grow(1.0)
        .min_w(0.0)
        .px(space::SM)
        .py(space::XS)
        .radius(radius::SM)
        .fill(p.muted)
        .color(if valid { p.fg } else { p.danger })
        .on_edit(|st: &mut State| &mut st.theme_edit_buf)
        .on_submit(|st: &mut State, _tx| crate::theme_commit_hex(st));
    let hex_row = row()
        .center_y()
        .gap(space::SM)
        .child(
            el().w(30.0)
                .h(30.0)
                .radius(radius::SM)
                .fill(cur)
                .border(1.0, p.border),
        )
        .child(hex_input);

    // --- Live contrast of this colour against every surface it must read on.
    let pairs = crate::theme::contrast_pairs_for(i);
    let mut col_body = col()
        .key(format!("theme-picker-{raw}"))
        .gap(space::MD)
        .child(
            row()
                .center_y()
                .gap(space::SM)
                .child(
                    text(label)
                        .font(type_::LABEL)
                        .color(p.fg)
                        .grow(1.0)
                        .min_w(0.0)
                        .truncate(),
                )
                .child(theme_chip(
                    "theme-picker-done".into(),
                    t!("settings.themeDone").to_string(),
                    p,
                    crate::close_theme_picker,
                )),
        )
        .child(sv)
        .child(hue)
        .child(hex_row);
    if !pairs.is_empty() {
        let mut contrast = col().gap(space::XS).child(
            text(t!("settings.themeContrast").to_string())
                .font(type_::CAPTION)
                .color(p.text_secondary),
        );
        for (pair, ink, surface, crit) in pairs {
            contrast = contrast.child(picker_contrast_row(pair, ink, surface, crit, draft, p));
        }
        col_body = col_body.child(contrast);
    }
    col_body
}

/// One row of the picker's contrast readout: a chip showing the ink colour as a
/// dot on its surface, a plain-language description of the pair ("Text on the
/// background"), and a plain verdict with the exact ratio ("Easy to read ·
/// 15.7:1"). A critical pair that fails AA blocks the save; a soft one warns.
pub(crate) fn picker_contrast_row(
    pair: usize,
    ink: usize,
    surface: usize,
    critical: bool,
    draft: &crate::theme::ThemeSpec,
    p: &Palette,
) -> El {
    let fg = color_or(draft.colors.get(ink), p.fg);
    let bg = color_or(draft.colors.get(surface), p.bg);
    let ratio = crate::theme::contrast(draft.colors.get(ink), draft.colors.get(surface));
    let (vcolor, verdict) = contrast_verdict(ratio, critical, p);
    row()
        .center_y()
        .gap(space::SM)
        .child(
            // The ink colour as a dot on its surface, so the pair being measured
            // reads at a glance.
            el().w(28.0)
                .h(28.0)
                .radius(radius::SM)
                .fill(bg)
                .border(1.0, p.border)
                .center()
                .child(el().w(12.0).h(12.0).radius(radius::FULL).fill(fg)),
        )
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .child(
                    text(contrast_pair_desc(pair))
                        .font(type_::CAPTION)
                        .color(p.fg)
                        .truncate(),
                )
                .child(
                    text(format!("{verdict} · {ratio:.1}:1"))
                        .font(type_::CAPTION)
                        .color(vcolor)
                        .truncate(),
                ),
        )
}

/// A small live preview of the draft palette: a card with the theme name, a
/// secondary line, a primary button, and the status dots.
/// A subtle format-badge pill, matching the Tracks table's style: the format
/// colour as text on a faint wash of itself.
pub(crate) fn theme_pill(label: &str, color: rune::Color, _pal: &Palette) -> El {
    text(label.to_string())
        .font(type_::CAPTION)
        .px(space::XS)
        .py(space::XXS)
        .radius(radius::XS)
        .fill(color.alpha(0.18))
        .color(color)
}

/// A status legend item: a coloured dot and its label, so each status colour is
/// read in context (and `warning` is clearly visible, not just a bare dot).
pub(crate) fn theme_status_item(dot: rune::Color, label: String, pal: &Palette) -> El {
    row()
        .center_y()
        .gap(space::XS)
        .child(el().w(9.0).h(9.0).radius(radius::FULL).fill(dot))
        .child(text(label).font(type_::CAPTION).color(pal.fg))
}

/// A mock track row for the preview: a small cover, title over artist, and a
/// format badge, so the card surface, text hierarchy and badge all read in list
/// context.
pub(crate) fn theme_preview_entry(
    title: &str,
    artist: &str,
    badge: &str,
    badge_color: rune::Color,
    pal: &Palette,
) -> El {
    row()
        .center_y()
        .gap(space::SM)
        .px(space::XS)
        .py(space::XS)
        .radius(radius::SM)
        .fill(pal.card)
        .child(el().w(28.0).h(28.0).radius(radius::XS).fill(pal.muted))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .child(
                    text(title.to_string())
                        .font(type_::CAPTION)
                        .color(pal.fg)
                        .truncate(),
                )
                .child(
                    text(artist.to_string()) // arch-allow: theme-preview sample track, not a real library artist
                        .font(type_::CAPTION)
                        .color(pal.text_secondary)
                        .truncate(),
                ),
        )
        .child(theme_pill(badge, badge_color, pal))
}

/// A realistic, validated live preview: the theme applied to a now-playing card
/// and a short track list (surfaces, text hierarchy, the primary action, format
/// badges) with a status legend. Every token appears in a real context, so a bad
/// choice shows immediately. Demo titles are placeholders, not translated.
pub(crate) fn theme_preview_block(name: &str, pal: &Palette) -> El {
    let flac = "FLAC";
    let dsd = "DSD";
    let (t1, a1) = ("Nightfall", "Aurora Fields");
    let (t2, a2) = ("Open Skies", "Beacon");

    // The now-playing card: cover, title over artist, and a Play action.
    let now = row()
        .center_y()
        .gap(space::SM)
        .fill(pal.card)
        .padding(space::SM)
        .radius(radius::SM)
        .border(1.0, pal.border)
        .child(
            el().w(40.0)
                .h(40.0)
                .radius(radius::XS)
                .fill(pal.primary.alpha(0.28))
                .border(1.0, pal.border),
        )
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .child(
                    text(name.to_string())
                        .font(type_::ITEM_STRONG)
                        .color(pal.fg)
                        .truncate(),
                )
                .child(
                    text(a1.to_string())
                        .font(type_::CAPTION)
                        .color(pal.text_secondary)
                        .truncate(),
                ),
        )
        .child(
            text(t!("settings.themePreviewPlay").to_string())
                .font(type_::LABEL)
                .px(space::SM)
                .py(space::XXS)
                .radius(radius::SM)
                .fill(pal.primary)
                .color(pal.bg),
        );

    col()
        .key("theme-preview")
        .gap(space::SM)
        .padding(space::MD)
        .radius(radius::MD)
        .fill(pal.bg)
        .border(1.0, pal.border)
        .child(
            text(t!("settings.themePreviewNowPlaying").to_string())
                .font(type_::LABEL)
                .color(pal.text_secondary),
        )
        .child(now)
        .child(
            col()
                .gap(space::XXS)
                .child(theme_preview_entry(t1, a1, flac, pal.format_lossless, pal))
                .child(theme_preview_entry(t2, a2, dsd, pal.format_dsd, pal)),
        )
        .child(
            row()
                .gap(space::MD)
                .flex_wrap()
                .child(theme_status_item(pal.online, token_label(8), pal))
                .child(theme_status_item(pal.warning, token_label(9), pal))
                .child(theme_status_item(pal.danger, token_label(10), pal)),
        )
}

/// A small section label inside the editor (web-form convention).
pub(crate) fn editor_section_label(text_s: String, p: &Palette) -> El {
    text(text_s).font(type_::LABEL).color(p.text_secondary)
}

/// The colour tokens grouped by role, so the editor reads as a few short lists
/// instead of one flat wall of thirteen. Indices are into `theme::TOKEN_NAMES`.
pub(crate) const TOKEN_GROUPS: [&[usize]; 5] = [
    &[0, 2, 5, 6], // Surfaces: bg, card, muted, border
    &[1, 7],       // Text: fg, text_secondary
    &[3, 4],       // Brand: primary, accent
    &[8, 9, 10],   // Status: online, warning, danger
    &[11, 12],     // Format badges: lossless, dsd
];

/// The localized heading for colour group `gi` (0..5).
pub(crate) fn group_label(gi: usize) -> String {
    match gi {
        0 => t!("settings.themeGroupSurfaces"),
        1 => t!("settings.themeGroupText"),
        2 => t!("settings.themeGroupBrand"),
        3 => t!("settings.themeGroupStatus"),
        _ => t!("settings.themeGroupBadges"),
    }
    .to_string()
}

/// The editor's name field: a label over a full-width, comfortably padded text
/// input (a dedicated field rather than the thinner remote-connect one).
pub(crate) fn theme_name_field(s: &State, p: &Palette) -> El {
    col()
        .gap(space::XS)
        .child(
            text(t!("settings.themeName").to_string())
                .font(type_::LABEL)
                .color(p.text_secondary),
        )
        .child(
            text_input(&s.theme_name_buf, type_::BODY)
                .key("theme-editor-name")
                .label(t!("settings.themeName").to_string())
                .single_line()
                .w_full()
                .px(space::SM)
                .py(space::SM)
                .radius(radius::SM)
                .fill(p.muted)
                .color(p.fg)
                .border(1.0, p.border)
                .on_edit(|st: &mut State| &mut st.theme_name_buf),
        )
}

/// The editor's Dark-theme control: a labelled row with a compact On/Off toggle
/// (matching the Loudness-columns toggle), not a full-width filled bar.
pub(crate) fn theme_dark_toggle_row(on: bool, p: &Palette) -> El {
    row()
        .center_y()
        .gap(space::SM)
        .child(
            text(t!("settings.themeDarkToggle").to_string())
                .font(type_::ITEM)
                .color(p.fg)
                .grow(1.0),
        )
        .child(
            el().key("theme-editor-dark")
                .role("button")
                .label(t!("settings.themeDarkToggle").to_string())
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
                .on_press(crate::theme_editor_toggle_dark),
        )
}

/// The theme editor modal: an Identity section (name + dark), a responsive grid
/// of the 13 colour tokens, a live preview, a validation summary (including a
/// duplicate-name error), and Cancel / Save. `None` when closed. Width follows
/// the window so it stays usable on a narrow one.
pub(crate) fn theme_editor_overlay(s: &State, p: &Palette, cx: &Cx<State>) -> Option<El> {
    let ed = s.theme_editor.as_ref()?;
    let draft = crate::theme_editor_draft(s).unwrap_or_else(|| ed.draft.clone());
    // `p` is the active theme's palette (the app's one consistent theme); the
    // editor chrome uses it so the dialog always matches the app around it. The
    // theme being edited is shown in the preview pane + picker, below.
    let title = if ed.editing_existing.is_some() {
        t!("settings.themeEditTitle").to_string()
    } else {
        t!("settings.themeNew").to_string()
    };

    // Responsive: cap the dialog to the window width, so a narrow window still
    // fits (the colour grid reflows from three columns down to one).
    let vw = cx.layout_size("app-root").map_or(1100.0, |wh| wh[0]);
    let dialog_w = (vw - 96.0).clamp(300.0, 900.0);

    // Identity: name + dark toggle.
    let identity = col()
        .gap(space::MD)
        .child(theme_name_field(s, p))
        .child(theme_dark_toggle_row(draft.dark, p));

    // The form: identity, then the colour tokens in short role-grouped lists.
    let mut form = col()
        .gap(space::LG)
        .child(identity)
        .child(editor_section_label(
            t!("settings.themeColors").to_string(),
            p,
        ));
    for (gi, indices) in TOKEN_GROUPS.iter().enumerate() {
        let mut rows = row().gap(space::MD).flex_wrap();
        for &i in *indices {
            rows = rows.child(
                col()
                    .min_w(240.0)
                    .grow(1.0)
                    .child(theme_token_row(i, &draft, s, p)),
            );
        }
        form = form.child(
            col()
                .gap(space::SM)
                .child(
                    text(group_label(gi))
                        .font(type_::LABEL)
                        .color(p.text_secondary),
                )
                .child(rows),
        );
    }

    // The validated live preview (only when every colour parses) + messages.
    let preview = match draft.try_palette() {
        Some(pal) => theme_preview_block(&draft.name, &pal),
        None => text(t!("settings.themePreview").to_string())
            .font(type_::CAPTION)
            .color(p.text_secondary),
    };
    let result = crate::theme::validate_spec(&draft);
    let collides = crate::theme_name_collides(s, &draft);
    let has_error = collides || !result.errors.is_empty();
    let mut messages = col().key("theme-editor-messages").gap(space::XXS);
    if collides {
        messages = messages.child(
            text(t!("settings.themeDuplicateName", name => draft.name).to_string())
                .key("theme-editor-dup-error")
                .font(type_::CAPTION)
                .color(p.danger)
                .wrap(),
        );
    }
    for e in &result.errors {
        messages = messages.child(
            text(theme_issue_text(e))
                .font(type_::CAPTION)
                .color(p.danger)
                .wrap(),
        );
    }
    for w in &result.warnings {
        messages = messages.child(
            text(theme_issue_text(w))
                .font(type_::CAPTION)
                .color(p.warning)
                .wrap(),
        );
    }
    // The right pane is the colour picker while a token is selected (its own live
    // contrast is the feedback you need while picking), otherwise the preview.
    let right_pane = match s.theme_edit_token {
        Some(i) => theme_color_picker(i, &draft, s, p, cx),
        None => preview,
    };
    let preview_col = col()
        .key("theme-editor-preview-col")
        .w(300.0)
        .gap(space::MD)
        .child(right_pane)
        .child(messages);

    // Two panes: the form scrolls on the left, the preview stays beside it on a
    // wide window and wraps underneath on a narrow one.
    let body = row()
        .gap(space::LG)
        .flex_wrap()
        .child(
            col()
                .key("theme-editor-scroll")
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .max_h(460.0)
                .grow(1.0)
                .min_w(300.0)
                .child(form),
        )
        .child(preview_col);

    let buttons = row()
        .gap(space::SM)
        .flex_wrap()
        .justify_end()
        .child(organize_button(
            "theme-editor-cancel",
            t!("settings.cancel").to_string(),
            false,
            p,
            crate::close_theme_editor,
        ))
        .child(organize_button(
            "theme-editor-save",
            t!("settings.themeSave").to_string(),
            !has_error,
            p,
            crate::save_theme_editor,
        ));

    let dialog = col()
        .key("theme-editor")
        .focus_group()
        .w(dialog_w)
        .max_h(700.0)
        .fill(p.card)
        .radius(radius::LG)
        .border_sides([1.0; 4], p.border)
        .padding(space::XL)
        .gap(space::LG)
        .child(text(title).font(type_::HEADING).color(p.fg).wrap())
        .child(body)
        .child(buttons)
        .modal(true, crate::close_theme_editor);

    Some(
        col()
            .key("theme-editor-scrim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .center()
            .fill(Color::BLACK.alpha(0.45))
            .instant_changes()
            .child(dialog),
    )
}

/// One album-year source choice; the active source is filled with the primary
/// color (mirrors `theme_button`).
pub(crate) fn album_year_button(
    label: String,
    key: &str,
    src: AlbumYearSource,
    active: bool,
    p: &Palette,
) -> El {
    el().key(key.to_string())
        .role("button")
        .label(label.clone())
        .focusable(true)
        .padding(space::SM)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .fill(if active { p.primary } else { p.muted })
        .child(text(label).color(if active { p.bg } else { p.fg }))
        .on_press(move |s: &mut State| set_album_year(s, src))
}

/// The key identifying the language dropdown (its open state + panel anchor).
pub(crate) const LANG_PICKER: &str = "lang-picker";

/// The language choices as `(pref id, display title)`: "System" follows the OS
/// locale (its label localized), each shipped locale in its own native name. The
/// single source for both the dropdown's current-value label and its panel, keep
/// the ids in step with `crate::LOCALES`.
pub(crate) fn language_options() -> Vec<(String, String)> {
    vec![
        ("system".into(), t!("settings.langSystem").to_string()),
        ("en".into(), "English".into()),
        ("de".into(), "Deutsch".into()),
        ("es".into(), "Español".into()),
        ("zh".into(), "中文".into()),
        ("cs".into(), "Čeština".into()),
        ("ja".into(), "日本語".into()),
    ]
}

/// The current language's display label (falls back to System).
pub(crate) fn current_language_label(s: &State) -> String {
    language_options()
        .into_iter()
        .find(|(id, _)| id == &s.locale_pref)
        .map_or_else(|| t!("settings.langSystem").to_string(), |(_, title)| title)
}

/// The language picker: the shared themed `dropdown` trigger (the original's
/// `Select`). Its floating panel is mounted at the root by [`settings_overlays`].
pub(crate) fn language_dropdown(s: &State, p: &Palette) -> El {
    dropdown::trigger(
        LANG_PICKER,
        current_language_label(s),
        t!("settings.language").to_string(),
        p,
    )
}

/// One output-device choice; the active device is filled with the primary color.
/// `choice` is the device this button selects (`None` = follow the system
/// default). Full-width so a long device name has room (the whole row is the hit
/// target), mirroring `theme_button`'s selected-fill treatment.
pub(crate) fn device_button(
    label: String,
    caption: Option<String>,
    key: &str,
    choice: Option<String>,
    active: bool,
    p: &Palette,
) -> El {
    let fg = if active { p.bg } else { p.fg };
    // `min_w(0)` + `truncate` so a long device name (e.g. "Speakers (Realtek(R)
    // Audio)") shortens with an ellipsis instead of spilling outside the card.
    let mut body = col()
        .gap(space::XS)
        .grow(1.0)
        .min_w(0.0)
        .child(text(label.clone()).color(fg).truncate());
    let mut a11y = label;
    if let Some(c) = caption {
        a11y = format!("{a11y}, {c}");
        body = body.child(
            text(c)
                .font(type_::CAPTION)
                .color(if active { p.bg } else { p.text_secondary })
                .truncate(),
        );
    }
    el().key(key.to_string())
        .role("button")
        .label(a11y)
        .focusable(true)
        .padding(space::SM)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .fill(if active { p.primary } else { p.muted })
        .child(body)
        .on_press(move |s: &mut State| set_output_device(s, choice.clone()))
}

/// The picker caption for a device's connection: its transport, plus a "not
/// bit-perfect" warning for AirPlay / Bluetooth (they always transcode).
pub(crate) fn transport_caption(t: &Transport) -> String {
    let name = match t {
        Transport::BuiltIn => t!("settings.transportBuiltIn").to_string(),
        Transport::Usb => "USB".into(),
        Transport::Hdmi => "HDMI".into(),
        Transport::DisplayPort => "DisplayPort".into(),
        Transport::Thunderbolt => "Thunderbolt".into(),
        Transport::Bluetooth => "Bluetooth".into(),
        Transport::AirPlay => "AirPlay".into(),
        Transport::Virtual => t!("settings.transportVirtual").to_string(),
        Transport::Aggregate => t!("settings.transportAggregate").to_string(),
        Transport::Other(o) => o.clone(),
    };
    if t.can_be_bit_perfect() {
        name
    } else {
        format!("{name} · {}", t!("settings.notBitPerfect"))
    }
}

/// One indexing-speed choice; the active mode is filled with the primary color
/// (mirrors `device_button`). Selecting it applies + persists via
/// [`set_indexing_mode`].
pub(crate) fn indexing_mode_button(
    label: String,
    key: &str,
    mode: IndexingMode,
    active: bool,
    p: &Palette,
) -> El {
    el().key(key.to_string())
        .role("button")
        .label(label.clone())
        .focusable(true)
        .padding(space::SM)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .fill(if active { p.primary } else { p.muted })
        .child(text(label).color(if active { p.bg } else { p.fg }))
        .on_press(move |s: &mut State| set_indexing_mode(s, mode))
}

/// The "Indexing speed" control for the Sources page: a heading whose description
/// is the *selected* mode's plain-language explanation, plus the three mode
/// buttons. Built idiot-proof: every option is visible and the help text tells
/// you exactly what the current choice does.
pub(crate) fn indexing_section(s: &State, p: &Palette) -> El {
    let mode = s.indexing_mode;
    let desc = match mode {
        IndexingMode::Automatic => t!("settings.indexingAutoDesc"),
        IndexingMode::Maximum => t!("settings.indexingMaxDesc"),
        IndexingMode::Gentle => t!("settings.indexingGentleDesc"),
    };
    col()
        .gap(space::SM)
        .child(heading(
            t!("settings.indexing").to_string(),
            desc.to_string(),
            p,
        ))
        .child(
            row()
                .gap(space::XS)
                .flex_wrap()
                .child(indexing_mode_button(
                    t!("settings.indexingModeAuto").to_string(),
                    "indexing-auto",
                    IndexingMode::Automatic,
                    mode == IndexingMode::Automatic,
                    p,
                ))
                .child(indexing_mode_button(
                    t!("settings.indexingModeMax").to_string(),
                    "indexing-max",
                    IndexingMode::Maximum,
                    mode == IndexingMode::Maximum,
                    p,
                ))
                .child(indexing_mode_button(
                    t!("settings.indexingModeGentle").to_string(),
                    "indexing-gentle",
                    IndexingMode::Gentle,
                    mode == IndexingMode::Gentle,
                    p,
                )),
        )
}

/// One background-loudness-analysis choice; mirrors [`indexing_mode_button`]. Selecting it
/// applies + persists via [`set_loudness_analysis_mode`].
pub(crate) fn loudness_mode_button(
    label: String,
    key: &str,
    mode: LoudnessAnalysisMode,
    active: bool,
    p: &Palette,
) -> El {
    el().key(key.to_string())
        .role("button")
        .label(label.clone())
        .focusable(true)
        .padding(space::SM)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .fill(if active { p.primary } else { p.muted })
        .child(text(label).color(if active { p.bg } else { p.fg }))
        .on_press(move |s: &mut State| set_loudness_analysis_mode(s, mode))
}

/// The "Background loudness analysis" control: a heading whose description is the selected
/// mode's plain-language explanation, plus the three mode buttons. Governs the scan-time
/// Tier-2 sweep that fills the library loudness/DR column. Throttled yields to active
/// playback so the sweep never causes dropouts; Off is zero background CPU.
pub(crate) fn loudness_analysis_section(s: &State, p: &Palette) -> El {
    let mode = s.loudness_mode;
    let desc = match mode {
        LoudnessAnalysisMode::Off => t!("settings.loudnessOffDesc"),
        LoudnessAnalysisMode::Throttled => t!("settings.loudnessThrottledDesc"),
        LoudnessAnalysisMode::Full => t!("settings.loudnessFullDesc"),
    };
    let mut c = col()
        .gap(space::SM)
        .child(heading(
            t!("settings.loudnessAnalysis").to_string(),
            desc.to_string(),
            p,
        ))
        .child(
            row()
                .gap(space::XS)
                .flex_wrap()
                .child(loudness_mode_button(
                    t!("settings.loudnessModeOff").to_string(),
                    "loudness-off",
                    LoudnessAnalysisMode::Off,
                    mode == LoudnessAnalysisMode::Off,
                    p,
                ))
                .child(loudness_mode_button(
                    t!("settings.loudnessModeThrottled").to_string(),
                    "loudness-throttled",
                    LoudnessAnalysisMode::Throttled,
                    mode == LoudnessAnalysisMode::Throttled,
                    p,
                ))
                .child(loudness_mode_button(
                    t!("settings.loudnessModeFull").to_string(),
                    "loudness-full",
                    LoudnessAnalysisMode::Full,
                    mode == LoudnessAnalysisMode::Full,
                    p,
                )),
        );
    // Live sweep progress: how many tracks are still queued for analysis. Shown only while
    // the sweep has work left; it fades out once the library is fully analyzed.
    if s.analysis_pending > 0 {
        c = c.child(
            text(t!("settings.loudnessAnalyzing", count => s.analysis_pending).to_string())
                .key("loudness-analyzing")
                .color(p.text_secondary),
        );
    }
    c
}

// ── Cards (one per settings group) ───────────────────────────────────────────

/// Appearance: a System / Light / Dark theme override.
/// A show/hide toggle for one primary nav item: filled primary when shown,
/// muted when hidden. Clicking flips it (persisted). The now-showing route can
/// be hidden too, the Settings gear stays in the footer, so the nav can never
/// strand the user.
pub(crate) fn nav_toggle(id: &'static str, visible: bool, p: &Palette) -> El {
    el().key(format!("nav-toggle-{id}"))
        .role("button")
        .label(nav_label(id))
        .focusable(true)
        .padding(space::SM)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .fill(if visible { p.primary } else { p.muted })
        .child(
            text(if visible {
                t!("settings.navShown").to_string()
            } else {
                t!("settings.navHidden").to_string()
            })
            .color(if visible { p.bg } else { p.fg }),
        )
        .on_press(move |s: &mut State| set_nav_visible(s, id, !s.nav_visible(id)))
}

/// Navigation: one show/hide toggle per primary sidebar item, so the user
/// decides which pages appear (the original's configurable nav).
pub(crate) fn navigation_card(s: &State, p: &Palette) -> El {
    let mut c = card("navigation", p).child(heading(
        t!("settings.navigation").to_string(),
        t!("settings.navigationDesc").to_string(),
        p,
    ));
    for def in NAV_DEFS {
        c = c.child(
            row()
                .key(format!("nav-row-{}", def.id))
                .center_y()
                .child(
                    text(nav_label(def.id))
                        .font(type_::ITEM)
                        .color(p.fg)
                        .grow(1.0),
                )
                .child(nav_toggle(def.id, s.nav_visible(def.id), p)),
        );
    }
    c
}

pub(crate) fn appearance_card(s: &State, p: &Palette) -> El {
    card("appearance", p)
        .child(heading(
            t!("settings.appearance").to_string(),
            t!("settings.appearanceDesc").to_string(),
            p,
        ))
        .child(
            row()
                .key("album-year-row")
                .center_y()
                .gap(space::SM)
                .flex_wrap()
                .child(
                    text(t!("settings.albumYear").to_string())
                        .font(type_::ITEM)
                        .color(p.fg)
                        .grow(1.0),
                )
                .child(
                    row()
                        .gap(space::XS)
                        .child(album_year_button(
                            t!("settings.albumYearOriginal").to_string(),
                            "album-year-original",
                            AlbumYearSource::Original,
                            s.album_year == AlbumYearSource::Original,
                            p,
                        ))
                        .child(album_year_button(
                            t!("settings.albumYearRelease").to_string(),
                            "album-year-release",
                            AlbumYearSource::Release,
                            s.album_year == AlbumYearSource::Release,
                            p,
                        )),
                ),
        )
        .child(
            row()
                .key("loudness-columns-row")
                .center_y()
                .gap(space::SM)
                .flex_wrap()
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(space::XXS)
                        .child(
                            text(t!("settings.loudnessColumns").to_string())
                                .font(type_::ITEM)
                                .color(p.fg),
                        )
                        .child(
                            text(t!("settings.loudnessColumnsDesc").to_string())
                                .font(type_::CAPTION)
                                .color(p.text_secondary)
                                .wrap(),
                        ),
                )
                .child(loudness_columns_toggle(s.show_loudness_columns, p)),
        )
        .child(
            // Label stacked ABOVE the three-way control (not beside it): the segmented
            // control is wide, and sitting it next to a grown label column latches the
            // whole settings column wider than a narrow window. Stacked, the control gets
            // the full content width and its segments wrap within it.
            col()
                .key("artist-grouping-row")
                .min_w(0.0)
                .gap(space::SM)
                .child(
                    col()
                        .min_w(0.0)
                        .gap(space::XXS)
                        .child(
                            text(t!("settings.artistGrouping").to_string())
                                .font(type_::ITEM)
                                .color(p.fg),
                        )
                        .child(
                            text(t!("settings.artistGroupingDesc").to_string())
                                .font(type_::CAPTION)
                                .color(p.text_secondary)
                                .wrap(),
                        ),
                )
                .child(artist_credit_view_selector(s.artist_credit_view, p)),
        )
}

/// The Roon-style artist-credit grouping selector: a three-way segmented control
/// (Main / Performers / All credits), the active segment filled `primary`. Persisted via
/// [`set_artist_credit_view`]; the Artists grid regroups on the next frame.
pub(crate) fn artist_credit_view_selector(current: ArtistCreditView, p: &Palette) -> El {
    let seg = |view: ArtistCreditView, key: &'static str, label: String| {
        let active = view == current;
        el().key(key)
            .role("button")
            .label(label.clone())
            .focusable(true)
            .px(space::SM)
            .py(space::XS)
            .radius(radius::SM)
            .cursor(Cursor::Pointer)
            .fill(if active { p.primary } else { p.muted })
            .child(
                text(label)
                    .font(type_::LABEL)
                    .color(if active { p.bg } else { p.fg }),
            )
            .on_press(move |s: &mut State| set_artist_credit_view(s, view))
    };
    // `flex_wrap` + `min_w(0)` so the three segments wrap onto a second line (and the
    // control stops contributing its full one-line width as min-content) rather than
    // latching the whole settings column wider than a narrow window.
    row()
        .gap(space::XS)
        .flex_wrap()
        .min_w(0.0)
        .child(seg(
            ArtistCreditView::Main,
            "artist-view-main",
            t!("settings.creditViewMain").to_string(),
        ))
        .child(seg(
            ArtistCreditView::Performers,
            "artist-view-performers",
            t!("settings.creditViewPerformers").to_string(),
        ))
        .child(seg(
            ArtistCreditView::AllCredits,
            "artist-view-all",
            t!("settings.creditViewAll").to_string(),
        ))
}

/// The loudness-columns on/off switch (a filled pill), persisted via
/// [`set_show_loudness_columns`]. Filled `primary` when the per-track DR/LUFS columns
/// are shown, muted when hidden.
pub(crate) fn loudness_columns_toggle(on: bool, p: &Palette) -> El {
    el().key("loudness-columns-toggle")
        .role("button")
        .label(t!("settings.loudnessColumns").to_string())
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
        .on_press(move |s: &mut State| set_show_loudness_columns(s, !s.show_loudness_columns))
}

/// Behavior: app-lifecycle preferences. Today just minimize-to-tray (keep running when
/// the window is closed); a natural home for future "launch on startup" and similar.
pub(crate) fn behavior_card(s: &State, p: &Palette) -> El {
    let mut c = card("behavior", p)
        .child(heading(
            t!("settings.behavior").to_string(),
            t!("settings.behaviorDesc").to_string(),
            p,
        ))
        .child(
            row()
                .key("minimize-to-tray-row")
                .center_y()
                .gap(space::SM)
                .flex_wrap()
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(space::XXS)
                        .child(
                            text(t!("settings.minimizeToTray").to_string())
                                .font(type_::ITEM)
                                .color(p.fg),
                        )
                        .child(
                            text(t!("settings.minimizeToTrayDesc").to_string())
                                .font(type_::CAPTION)
                                .color(p.text_secondary)
                                .wrap(),
                        ),
                )
                .child(minimize_to_tray_toggle(s.minimize_to_tray, p)),
        );
    // Dev-only: hide the Devices button from the sidebar. Shown only when the device
    // manager is available (debug builds, or SOUL_AUDIO_PLAYER_DEVICE_MANAGER set), so
    // a shipped release never renders this toggle.
    if crate::devices::enabled() {
        c = c.child(hide_device_manager_row(s, p));
    }
    c
}

/// The dev-only "hide the Devices button" row: label, description, and the toggle.
fn hide_device_manager_row(s: &State, p: &Palette) -> El {
    row()
        .key("hide-device-manager-row")
        .center_y()
        .gap(space::SM)
        .flex_wrap()
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(space::XXS)
                .child(
                    text(t!("settings.hideDeviceManager").to_string())
                        .font(type_::ITEM)
                        .color(p.fg),
                )
                .child(
                    text(t!("settings.hideDeviceManagerDesc").to_string())
                        .font(type_::CAPTION)
                        .color(p.text_secondary)
                        .wrap(),
                ),
        )
        .child(hide_device_manager_toggle(s.hide_device_manager, p))
}

/// The hide-Devices-button on/off switch (a filled pill), persisted via
/// `set_hide_device_manager`. Filled `primary` when the button is hidden.
pub(crate) fn hide_device_manager_toggle(on: bool, p: &Palette) -> El {
    el().key("hide-device-manager-toggle")
        .role("button")
        .label(t!("settings.hideDeviceManager").to_string())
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
        .on_press(move |s: &mut State| crate::set_hide_device_manager(s, !s.hide_device_manager))
}

/// The minimize-to-tray on/off switch (a filled pill), persisted via
/// [`set_minimize_to_tray`]. Filled `primary` when closing keeps the app in the tray,
/// muted when a close quits.
pub(crate) fn minimize_to_tray_toggle(on: bool, p: &Palette) -> El {
    el().key("minimize-to-tray-toggle")
        .role("button")
        .label(t!("settings.minimizeToTray").to_string())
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
        .on_press(move |s: &mut State| set_minimize_to_tray(s, !s.minimize_to_tray))
}

/// Language: a dropdown of System (follow the OS) plus each shipped locale in its
/// native name.
pub(crate) fn language_card(s: &State, p: &Palette) -> El {
    card("language", p)
        .child(heading(
            t!("settings.language").to_string(),
            t!("settings.languageDesc").to_string(),
            p,
        ))
        .child(language_dropdown(s, p))
}
