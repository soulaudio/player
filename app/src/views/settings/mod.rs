//! Settings page: a left category rail (Appearance / Music Data / Audio /
//! About) switching a content pane of grouped **cards**, mirroring the original
//! soul-audio-player's `SettingsLayout` (a narrow nav aside + a `max-w` content column
//! of rounded `bg-muted` cards, each a heading + description per group).
//!
//! The groups manage: the Day/Night theme and UI language (Appearance), the
//! host's watched-folder set (Music Data), the output device + ReplayGain
//! (Audio), and the running version / updater (About). Add-source uses the
//! native folder dialog, Rune's IME is pre-release, so there is no text entry
//! here. The rail lives INSIDE this page (not the main sidebar), so it only
//! shows while Settings is routed.
#![forbid(unsafe_code)]

use std::path::Path;

use rune::{
    Align, Color, Cursor, Cx, Drag, El, FileDialogOptions, Icon, Live, Phase, ScrollSpec, Tx,
    WheelEvent, col, el, icon, row, text, text_input,
};
use soul_player_host::device_transport::Transport;
use soul_player_host::organize;
use soul_player_host::{
    BandKind, DspUnit, GAIN_LIMIT_DB, RemoteHealth, ReplayGainMode, SkipReason, SkippedGroup,
    SourceKind, SourceStatus,
};

use crate::config::{AlbumYearSource, ArtistCreditView};
use crate::organize_job::{
    self, has_disc_folder_variant, layout_presets, plan_import, split_template_id,
};
use crate::plural::tn;
use crate::theme::Palette;
use crate::ui::{fx, radius, space, type_};
use crate::views::dialog;
use crate::views::dropdown;
use crate::views::icons;
use crate::views::scrollbar;
use crate::views::sidebar::{NAV_DEFS, nav_label};
use crate::views::slider::slider;
use crate::{
    NumField, OrganizePhase, SettingsTab, State, add_dsp_unit, add_eq_band, apply_and_save,
    apply_watch, close_dropdown, close_remote_form, commit_dsp_rename, commit_eq_edit,
    commit_profile_rename, connect_remote_source, cycle_eq_band_kind, delete_profile,
    disconnect_remote_source, duplicate_profile, eq_edit_start, eq_num_drag_end, eq_num_drag_move,
    eq_num_drag_start, eq_num_scroll, export_eq, export_profile, import_eq, import_profile,
    log_scan_error, new_profile, open_remote_form, organize_begin, organize_confirm,
    organize_dismiss, organize_ready, reconnect_remote_now, remove_dsp_unit, remove_eq_band,
    reorder_dsp_units, scan_in_background, set_active_theme, set_album_year,
    set_artist_credit_view, set_dsp_unit_enabled, set_eq_band_enabled, set_eq_band_kind,
    set_eq_card_auto_headroom, set_eq_preamp, set_exclusive, set_exclusive_strict,
    set_indexing_mode, set_locale_pref, set_loudness_analysis_mode, set_managed_dest,
    set_managed_disc_folders, set_managed_layout, set_managed_strategy, set_minimize_to_tray,
    set_nav_visible, set_output_device, set_settings_tab, set_show_loudness_columns,
    start_dsp_rename, start_profile_rename, switch_profile, toggle_dsp_expanded,
    toggle_eq_bands_expanded, toggle_remote_enabled, unit_bands, unit_enabled, unit_preamp,
};
use soul_player_host::{IndexingMode, LoudnessAnalysisMode};

use crate::missing::{MissingGroup, MissingTrack};
use crate::{
    ask_forget_missing_group, ask_forget_missing_selected, cancel_forget_missing,
    close_missing_review, confirm_forget_missing, open_missing_review, relink_missing,
    toggle_missing, toggle_missing_group,
};

/// Points of trackpad `precise` wheel travel that make one discrete number-box step,
/// so a fine two-finger scroll accumulates into steps instead of flying or stalling.
const WHEEL_NOTCH_PX: f32 = 16.0;

/// Width of the category rail (the original's narrow settings `aside`, widened
/// to seat an icon + label per row).
const NAV_WIDTH: f32 = 184.0;
/// Width cap on the content column (the original's `max-w-4xl mx-auto`).
const CONTENT_MAX_W: f32 = 860.0;

fn basename(p: &std::path::Path) -> String {
    p.file_name().map_or_else(
        || p.to_string_lossy().into_owned(),
        |n| n.to_string_lossy().into_owned(),
    )
}

// ── Card scaffolding ─────────────────────────────────────────────────────────

/// A settings group as a card: a rounded, padded panel on the card surface,
/// mirrors the original's `bg-muted/30 rounded-lg p-6`.
fn card(key: &str, p: &Palette) -> El {
    col()
        .key(key.to_string())
        // Fill the content column so every card shares one width and left edge,
        // regardless of how wide its own controls are (the About card's lone
        // version line would otherwise shrink the whole column and drift centred).
        .w_full()
        .fill(p.card)
        .radius(radius::LG)
        .padding(space::LG)
        .gap(space::MD)
}

/// A card's heading: a bold title over a secondary-colour description line.
/// Both `wrap` so a longer-locale description reflows onto more lines instead of
/// forcing the card (or, in the Music Data header, its action buttons) to
/// overflow, the heading's intrinsic width then falls to its widest word, so a
/// `shrink`-ing parent can give the row's trailing controls their space.
fn heading(title: String, desc: String, p: &Palette) -> El {
    col()
        .gap(space::XXS)
        .child(text(title).font(type_::TITLE).color(p.fg).wrap())
        .child(
            text(desc)
                .font(type_::CAPTION)
                .color(p.text_secondary)
                .wrap(),
        )
}

// ── Category rail ────────────────────────────────────────────────────────────

/// One category row: an icon + label that switches `State::settings_tab`. The
/// active row is filled with the primary colour (like the original's
/// `bg-primary` active item); the rest tint faintly on hover. Pointer cursor
/// throughout.
fn category_item(
    key: &str,
    glyph: &'static Icon,
    label: String,
    tab: SettingsTab,
    active: bool,
    p: &Palette,
    // A horizontal (mobile tab-strip) item sizes to its content so the tabs pack
    // side by side and wrap; the vertical rail item fills the rail width.
    horizontal: bool,
) -> El {
    let fg = if active { p.bg } else { p.text_secondary };
    let mut item = el()
        .key(key.to_string())
        .role("tab")
        .label(label.clone())
        .focusable(true)
        .px(space::MD)
        .py(space::SM)
        .radius(radius::MD)
        .cursor(Cursor::Pointer);
    if !horizontal {
        item = item.w_full();
    }
    let item = item
        .child(
            row()
                .gap(space::SM)
                .center_y()
                .child(icon(glyph, 18.0).color(fg))
                .child(text(label).font(type_::ITEM_STRONG).color(fg)),
        )
        .on_press(move |s: &mut State| set_settings_tab(s, tab));
    if active {
        item.fill(p.primary)
    } else {
        item.hover(p.fg.alpha(0.07))
    }
}

/// The left category rail: Appearance / Music Data / Audio / Keyboard / About,
/// each icon + label. Music Data uses the music note and Audio the speaker;
/// Appearance / Keyboard / About use the palette / keyboard / info glyphs added
/// to `views::icons`.
fn category_nav(s: &State, p: &Palette, horizontal: bool) -> El {
    let tab = s.settings_tab;
    // Desktop: a vertical rail with a right border. Mobile: a horizontal tab strip
    // with a bottom border that WRAPS onto as many rows as the width needs, so the
    // categories ride above the content (and every one stays visible and on-window)
    // instead of stealing 184px beside it.
    let nav = if horizontal {
        row()
            .key("settings-nav")
            .w_full()
            .border_sides([0.0, 0.0, 1.0, 0.0], p.border)
            .px(space::MD)
            .pt(space::SM)
            .pb(space::SM)
            .gap(space::XS)
            .flex_wrap()
    } else {
        col()
            .key("settings-nav")
            .w(NAV_WIDTH)
            .h_full()
            .border_sides([0.0, 1.0, 0.0, 0.0], p.border)
            // Top inset `LG` so the first category item's box lines up with the main
            // sidebar's first nav item and the content pane's first card; sides and
            // bottom stay `MD`.
            .px(space::MD)
            .pt(space::LG)
            .pb(space::MD)
            .gap(space::XXS)
    };
    nav.child(category_item(
        "cat-appearance",
        &icons::PALETTE,
        t!("settings.appearance").to_string(),
        SettingsTab::Appearance,
        tab == SettingsTab::Appearance,
        p,
        horizontal,
    ))
    .child(category_item(
        "cat-music-data",
        &icons::MUSIC,
        t!("settings.musicData").to_string(),
        SettingsTab::MusicData,
        tab == SettingsTab::MusicData,
        p,
        horizontal,
    ))
    .child(category_item(
        "cat-audio",
        &icons::VOLUME,
        t!("settings.audio").to_string(),
        SettingsTab::Audio,
        tab == SettingsTab::Audio,
        p,
        horizontal,
    ))
    .child(category_item(
        "cat-keyboard",
        &icons::KEYBOARD,
        t!("settings.keyboard").to_string(),
        SettingsTab::Keyboard,
        tab == SettingsTab::Keyboard,
        p,
        horizontal,
    ))
    .child(category_item(
        "cat-updates",
        &icons::DOWNLOAD,
        t!("settings.updates").to_string(),
        SettingsTab::Updates,
        tab == SettingsTab::Updates,
        p,
        horizontal,
    ))
    .child(category_item(
        "cat-about",
        &icons::INFO,
        t!("settings.about").to_string(),
        SettingsTab::About,
        tab == SettingsTab::About,
        p,
        horizontal,
    ))
}

// ── Leaf controls ────────────────────────────────────────────────────────────

mod sources;
pub(crate) use sources::*;

mod appearance;
pub(crate) use appearance::*;
mod audio;
pub(crate) use audio::*;
mod history;
mod metadata;
mod radio;

/// Music Data: the watched-folder set (+ Add Source / Rescan, one row per
/// folder). Named like the original Soul Audio Player so the heading doesn't clash
/// with the sidebar's "Tracks" library view.
fn music_data_card(s: &State, p: &Palette) -> El {
    let mut c = card("sources", p).child(
        row()
            .w_full()
            .gap(space::MD)
            // Keep the heading readable (a min width) and grow it to fill; group the
            // action buttons so, when the card is too narrow for all three on one line,
            // `flex_wrap` drops the WHOLE button group to its own line below the heading
            // instead of crushing the heading to a sliver and ballooning the buttons.
            // `items_start` keeps the buttons at their natural height (no cross-stretch).
            .items_start()
            .flex_wrap()
            .child(
                heading(
                    t!("settings.musicData").to_string(),
                    t!("settings.musicDataDesc").to_string(),
                    p,
                )
                .grow(1.0)
                .min_w(180.0),
            )
            .child(
                row()
                    .gap(space::SM)
                    .items_center()
                    .child(rescan_button(s, p))
                    .child(add_source_trigger(p)),
            ),
    );
    // A missing-files notice from the most recent scan (host `Event::TracksMissing`),
    // cleared on the next Sources refresh. Accent colour so it reads as "action
    // needed" (the Task 9 "Review" affordance opens the per-file list). `wrap` so a
    // long locale string can't push it off the card.
    if let Some((_root, count)) = &s.missing_notice {
        c = c.child(
            text(tn("settings.missingFilesNotice", *count))
                .key("missing-notice")
                .color(p.accent)
                .wrap(),
        );
    }
    // A reassuring "found again" notice (host `Event::TracksRelinked`), secondary
    // colour: nothing is broken, files that had gone missing are back.
    if let Some((_root, count)) = &s.found_again_notice {
        c = c.child(
            text(tn("settings.missingFilesFoundAgain", *count))
                .key("found-again-notice")
                .color(p.text_secondary)
                .wrap(),
        );
    }
    // A one-time "library identity rebuilt" notice (host `Event::LibraryIdentityRebuilt`):
    // the root's durable identity was lost, so a cold scan minted a new `source_uid`
    // and the app re-attached playlists + custom covers by file path. Secondary
    // colour: nothing was lost, it is reassurance (the re-attach already ran).
    if let Some(root) = &s.identity_rebuilt_notice {
        let name = basename(root);
        c = c.child(
            text(t!("settings.identityRebuiltNotice", name => name).to_string())
                .key("identity-rebuilt-notice")
                .color(p.text_secondary)
                .wrap(),
        );
    }
    // What the last scan passed over (host `Event::TracksSkipped`), cleared on the
    // next Sources refresh like the deletion warning above. Secondary colour, not
    // accent: nothing is broken and no action is required, it exists so a user
    // whose files are missing can see WHY instead of assuming a broken scan.
    if let Some((root, groups)) = &s.skip_notice {
        c = c.child(
            text(skip_notice_text(root, groups))
                .key("skip-notice")
                .color(p.text_secondary)
                .wrap(),
        );
    }
    // The user tried to add a source past the cap (see `open_add_source_menu`): say why, in
    // accent so it reads as "action needed" (remove one first), not a passive note.
    if s.source_limit_notice {
        c = c.child(
            text(t!("settings.sourceLimit", max => soul_player_host::MAX_SOURCES).to_string())
                .key("source-limit-notice")
                .color(p.accent)
                .wrap(),
        );
    }
    let rows = merged_source_rows(s);
    if rows.is_empty() {
        c = c.child(text(t!("settings.noSources").to_string()).color(p.text_secondary));
    } else {
        for (i, row_data) in rows.iter().enumerate() {
            c = c.child(source_row(s, p, row_data, i));
        }
    }
    // How hard the scanner may work when indexing these sources.
    c.child(indexing_section(s, p))
        // How the scan-time loudness/DR sweep runs (Off / Throttled / Full).
        .child(loudness_analysis_section(s, p))
}

/// The human-readable reason a format was passed over.
///
/// The two cases are genuinely different advice, which is the whole reason the
/// reason travels with the count: a disabled decoder means *this build* won't
/// play the file (another one would), while an unsupported format means no build
/// here will. Collapsing them into "skipped" throws that away.
fn skip_reason_label(reason: SkipReason) -> String {
    match reason {
        SkipReason::DecoderDisabled => t!("settings.skipDecoderDisabled").to_string(),
        SkipReason::UnsupportedFormat => t!("settings.skipUnsupportedFormat").to_string(),
    }
}

/// "3 files skipped in Rips: 2 .aac (decoder not enabled in this build), 1 .wma
/// (format not supported)".
///
/// The headline count is the SUM over groups, not the group count, with two
/// formats and three files those differ, and the number a user compares against
/// "what's missing from my library" is the file count.
///
/// A pure function over `(root, groups)` so the wording is testable without
/// standing up a UI: the assertion worth making here is about what the sentence
/// SAYS, not about how it is laid out.
fn skip_notice_text(root: &Path, groups: &[SkippedGroup]) -> String {
    let total: usize = groups.iter().map(|g| g.count).sum();
    // The folder's own name: the Sources card is narrow, and a full path pushes
    // the per-format reasons, the actionable part, off the end.
    let folder = root
        .file_name()
        .and_then(|f| f.to_str())
        .unwrap_or_default()
        .to_string();
    let detail = groups
        .iter()
        .map(|g| {
            t!(
                "settings.skipGroup",
                count => g.count,
                ext => g.extension,
                reason => skip_reason_label(g.reason),
            )
            .to_string()
        })
        .collect::<Vec<_>>()
        .join(", ");
    t!(
        "settings.filesSkipped",
        count => total,
        folder => folder,
        detail => detail,
    )
    .to_string()
}

// ── Managed Library (the write-path organizer: configure half) ───────────────

/// The key identifying the managed-library template picker (its open state +
/// panel anchor).
const MANAGED_TEMPLATE: &str = "managed-template";

/// The human label for a template preset id (ids come from `organize::presets()`).
/// Shown in the picker trigger + its panel.
fn preset_label(id: &str) -> String {
    match id {
        "artist-year-album" => t!("settings.preset.artist-year-album").to_string(),
        "genre-artist-album" => t!("settings.preset.genre-artist-album").to_string(),
        "flat" => t!("settings.preset.flat").to_string(),
        // "artist-album" is the default preset.
        _ => t!("settings.preset.artist-album").to_string(),
    }
}

/// A static illustrative destination path for a preset, so the user previews the
/// folder layout without any real file. Keyed to `organize::presets()`'s ids.
fn preset_example(id: &str) -> &'static str {
    match id {
        "artist-year-album" => "Daft Punk/2001 - Discovery/01 - One More Time.flac",
        "genre-artist-album" => "Electronic/Daft Punk/Discovery/01 - One More Time.flac",
        "flat" => "Daft Punk - One More Time.flac",
        _ => "Daft Punk/Discovery/01 - One More Time.flac",
    }
}

/// The same example as disc 1 of a multi-disc album, in the chosen multi-disc
/// layout (`1-01 - ` in the album folder, or a `Disc 1/` sub-folder). `None` for a
/// layout without album folders (`flat`), where disc numbers leave no trace.
fn preset_example_multi_disc(id: &str, disc_folders: bool) -> Option<&'static str> {
    Some(match (id, disc_folders) {
        ("flat", _) => return None,
        ("artist-year-album", false) => "Daft Punk/2001 - Discovery/1-01 - One More Time.flac",
        ("artist-year-album", true) => "Daft Punk/2001 - Discovery/Disc 1/01 - One More Time.flac",
        ("genre-artist-album", false) => "Electronic/Daft Punk/Discovery/1-01 - One More Time.flac",
        ("genre-artist-album", true) => {
            "Electronic/Daft Punk/Discovery/Disc 1/01 - One More Time.flac"
        }
        (_, false) => "Daft Punk/Discovery/1-01 - One More Time.flac",
        (_, true) => "Daft Punk/Discovery/Disc 1/01 - One More Time.flac",
    })
}

/// The template presets as `(id, human label)` for the dropdown panel, the ids
/// come from the organizer so the picker always matches the write path.
fn preset_options() -> Vec<(String, String)> {
    layout_presets()
        .into_iter()
        .map(|id| (id.to_string(), preset_label(id)))
        .collect()
}

/// The destination Browse button: opens the native folder dialog and persists the
/// pick. Folder dialog (not text entry) because Rune's IME is pre-release, same
/// as Add Source.
fn managed_browse_button(p: &Palette) -> El {
    el().key("managed-dest-browse")
        .role("button")
        .label(t!("settings.browse").to_string())
        .focusable(true)
        .padding(space::MD)
        .radius(radius::MD)
        .fill(p.muted)
        .center()
        .cursor(Cursor::Pointer)
        .child(text(t!("settings.browse").to_string()).color(p.fg))
        .on_press_tx(|_s: &mut State, tx: &mut Tx| {
            tx.open_folder(
                FileDialogOptions {
                    title: t!("settings.managedDestDialog").to_string(),
                    ..Default::default()
                },
                |s: &mut State, result, _tx| {
                    if let Ok(Some(path)) = result {
                        set_managed_dest(s, Some(path));
                    }
                },
            );
        })
}

/// The destination row: a label over the current path (or "Not set"), with the
/// Browse button trailing. The path column grows + shrinks to zero so a long path
/// truncates instead of shoving the button off the card.
fn managed_dest_row(s: &State, p: &Palette) -> El {
    let path_line = match &s.managed_dest {
        Some(dest) => text(dest.to_string_lossy().into_owned())
            .font(type_::BODY)
            .color(p.fg)
            .truncate(),
        None => text(t!("settings.notSet").to_string())
            .font(type_::BODY)
            .color(p.text_secondary),
    };
    row()
        .w_full()
        .gap(space::MD)
        .center_y()
        .child(
            col()
                .grow(1.0)
                .min_w(space::NONE)
                .child(
                    text(t!("settings.destination").to_string())
                        .font(type_::CAPTION)
                        .color(p.text_secondary),
                )
                .child(path_line),
        )
        .child(managed_browse_button(p))
}

/// The layout section: a label, the preset picker (the shared `dropdown`), and
/// example destination lines for the selected preset (keyed `managed-example`): a
/// single-disc track, then disc 1 of a multi-disc album in the chosen multi-disc
/// layout (omitted for `flat`).
fn managed_template_section(s: &State, p: &Palette) -> El {
    let (layout, disc_folders) = split_template_id(&s.managed_template);
    let mut example = col()
        .key("managed-example")
        .w_full()
        .gap(space::XXS)
        .child(
            text(t!("settings.example").to_string())
                .font(type_::CAPTION)
                .color(p.text_secondary)
                .wrap(),
        )
        .child(
            text(preset_example(layout).to_string())
                .key("managed-example-path")
                .font(type_::BODY)
                .color(p.fg)
                .wrap(),
        );
    if let Some(multi) = preset_example_multi_disc(layout, disc_folders) {
        example = example
            .child(
                text(t!("settings.exampleMultiDisc").to_string())
                    .font(type_::CAPTION)
                    .color(p.text_secondary)
                    .wrap(),
            )
            .child(
                text(multi.to_string())
                    .key("managed-example-multidisc")
                    .font(type_::BODY)
                    .color(p.fg)
                    .wrap(),
            );
    }
    col()
        .w_full()
        .gap(space::XS)
        .child(
            text(t!("settings.template").to_string())
                .key("managed-layout-caption")
                .font(type_::CAPTION)
                .color(p.text_secondary),
        )
        .child(dropdown::trigger(
            MANAGED_TEMPLATE,
            preset_label(layout),
            t!("settings.template").to_string(),
            p,
        ))
        // A static preview of where a file would land (no real file). `wrap`
        // keeps a long path inside the card instead of overflowing.
        .child(example)
}

/// The key identifying the managed-library Multi-disc albums picker.
const MANAGED_MULTI_DISC: &str = "managed-multidisc";

/// `(id, label)` choices of the Multi-disc albums picker.
fn multi_disc_options() -> Vec<(String, String)> {
    vec![
        (
            "one-folder".into(),
            t!("settings.multiDiscOneFolder").to_string(),
        ),
        (
            "disc-folders".into(),
            t!("settings.multiDiscFolders").to_string(),
        ),
    ]
}

/// The Multi-disc albums section: one folder (`1-01 - Title`) or disc sub-folders
/// (`Disc 1/01 - Title`). Absent for a layout with no album folder (`flat`).
fn managed_multi_disc_section(s: &State, p: &Palette) -> Option<El> {
    let (layout, disc_folders) = split_template_id(&s.managed_template);
    if !has_disc_folder_variant(layout) {
        return None;
    }
    let current = if disc_folders {
        t!("settings.multiDiscFolders")
    } else {
        t!("settings.multiDiscOneFolder")
    };
    Some(
        col()
            .w_full()
            .gap(space::XS)
            .child(
                text(t!("settings.multiDisc").to_string())
                    .font(type_::CAPTION)
                    .color(p.text_secondary),
            )
            .child(dropdown::trigger(
                MANAGED_MULTI_DISC,
                current.to_string(),
                t!("settings.multiDisc").to_string(),
                p,
            )),
    )
}

/// One strategy choice (Copy / Move); the active one is filled with the primary
/// colour (mirrors `theme_button`).
fn strategy_button(
    label: String,
    key: &str,
    strategy: organize::Strategy,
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
        .on_press(move |s: &mut State| set_managed_strategy(s, strategy))
}

/// The strategy section: a label over the Copy / Move toggle (wraps on a narrow
/// card).
fn managed_strategy_section(s: &State, p: &Palette) -> El {
    col()
        .w_full()
        .gap(space::XS)
        .child(
            text(t!("settings.strategy").to_string())
                .font(type_::CAPTION)
                .color(p.text_secondary),
        )
        .child(
            row()
                .gap(space::SM)
                .flex_wrap()
                .child(strategy_button(
                    t!("settings.copyFiles").to_string(),
                    "managed-copy",
                    organize::Strategy::Copy,
                    s.managed_strategy == organize::Strategy::Copy,
                    p,
                ))
                .child(strategy_button(
                    t!("settings.moveFiles").to_string(),
                    "managed-move",
                    organize::Strategy::Move,
                    s.managed_strategy == organize::Strategy::Move,
                    p,
                )),
        )
}

/// Managed Library: the write-path destination + template preset (layout plus the
/// Multi-disc albums choice, absent for `flat`) + Copy/Move strategy, persisted to
/// config. Configuring only: the copy/move itself runs from the Add source menu's
/// "Add music…" entry (the organize modal, see [`organize_overlay`]). Rendered
/// under the Sources card on the Music Data tab.
fn managed_library_card(s: &State, p: &Palette) -> El {
    let mut c = card("managed-library", p)
        .child(heading(
            t!("settings.managedLibrary").to_string(),
            t!("settings.managedLibraryDesc").to_string(),
            p,
        ))
        .child(managed_dest_row(s, p))
        .child(managed_template_section(s, p));
    if let Some(md) = managed_multi_disc_section(s, p) {
        c = c.child(md);
    }
    c.child(managed_strategy_section(s, p))
}

/// Output: a "System default" choice plus one button per enumerated output
/// device, stacked vertically (device names can be long, and a host may expose
/// many). The "System default" row is keyed off the pinned `State.output_device`
/// (`None` = system default); each device row is highlighted against the LIVE
/// active device, `State.output_device_active`, so a follow-default auto-switch
/// shows up here too, not just a manual pick. Selecting a device applies to the
/// NEXT playback session.
fn output_card(s: &State, p: &Palette) -> El {
    let mut choices = col()
        .key("output-devices")
        .gap(space::SM)
        .child(device_button(
            t!("settings.systemDefault").to_string(),
            None,
            "output-default",
            None,
            s.output_device.is_none(),
            p,
        ));
    for (i, name) in s.output_devices.iter().enumerate() {
        let active = s.output_device_active.as_deref() == Some(name.as_str());
        choices = choices.child(device_button(
            name.clone(),
            s.output_transports.get(name).map(transport_caption),
            &format!("output-{i}"),
            Some(name.clone()),
            active,
            p,
        ));
    }
    // While the first off-thread enumeration is still in flight, show a "scanning" row
    // (cpal's device enumeration can take a few seconds) so the list never looks mistakenly
    // empty; once it lands, fall back to the "none detected" message if there really are none.
    if s.output_devices_loading {
        choices =
            choices.child(text(t!("settings.scanningDevices").to_string()).color(p.text_secondary));
    } else if s.output_devices.is_empty() {
        choices =
            choices.child(text(t!("settings.noOutputDevices").to_string()).color(p.text_secondary));
    }
    card("sp-stage-output", p)
        .child(stage_header(
            p.primary,
            &icons::VOLUME,
            t!("settings.output").to_string(),
            Some(t!("settings.outputDesc").to_string()),
            None,
            false,
            p,
        ))
        .child(choices)
        .child(switch_row(
            "output-follow-default",
            t!("settings.followDefault").to_string(),
            t!("settings.followDefaultDesc").to_string(),
            s.follow_default,
            true,
            |s: &mut State| crate::set_follow_default(s, !s.follow_default),
            p,
        ))
}

/// Exclusive (bit-perfect) output: a toggle plus the live truth. When on and the
/// current stream is exclusive it's bit-perfect (primary dot + the device format);
/// when on but the device fell back to shared, that's shown honestly (accent dot);
/// off is plain shared output. Applies to the next playback session, like the
/// device choice.
/// What the Exclusive card should SAY about the current output, decided purely from
/// the toggle + live signal path + the host's resolved status, so the mapping (the
/// reason surfacing, the strict-stop case) is unit-tested without a live device. The
/// card turns this into a quality dot + i18n text.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ExclusiveDisplay {
    /// Not requested: shared by choice.
    Shared,
    /// Exclusive is active; the device format string (from the signal path).
    Active(String),
    /// Requested but fell back to shared; the device's reason.
    FellBack(String),
    /// Requested with strict mode and couldn't open, stopped; the reason.
    Stopped(String),
    /// Requested but nothing has opened a device yet (applies next session).
    Pending,
    /// This build has no exclusive backend at all, so the switch can't do
    /// anything, said up front rather than after the user flips it and gets
    /// shared output (or, under strict, silence).
    Unsupported,
}

/// `supported` is the build's exclusive capability
/// ([`soul_player_host::EXCLUSIVE_SUPPORTED`]). Passed in rather than read from
/// the constant here so BOTH branches stay testable on any platform, reading
/// it inside would make every case below unreachable (and the tests vacuous) on
/// a build without an exclusive backend, which is every Linux and macOS CI run.
fn exclusive_display(
    supported: bool,
    exclusive: bool,
    signal_path: Option<soul_player_host::SignalPath>,
    status: soul_player_host::ExclusiveStatus,
) -> ExclusiveDisplay {
    use crate::views::signal_path::exclusive_value;
    use soul_player_host::ExclusiveStatus;
    // Capability first: with no exclusive backend the request's outcome is
    // already known, whatever the toggle or the last spawn said.
    if !supported {
        return ExclusiveDisplay::Unsupported;
    }
    if !exclusive {
        return ExclusiveDisplay::Shared;
    }
    // The live signal path is authoritative for "exclusive right now" + its format.
    if let Some(sp) = signal_path.filter(|x| x.exclusive) {
        return ExclusiveDisplay::Active(exclusive_value(&sp));
    }
    // Requested but not (yet) active, the host status carries the real reason.
    match status {
        ExclusiveStatus::Unavailable(reason) => ExclusiveDisplay::Stopped(reason),
        ExclusiveStatus::FellBack(reason) => ExclusiveDisplay::FellBack(reason),
        _ => ExclusiveDisplay::Pending,
    }
}

/// How prominently the exclusive status reads. `Active` = bit-perfect right now (the
/// one "it's working" state); `Neutral` = plain shared output; `Attention` = requested
/// but not bit-perfect (pending / fell back / stopped). The card colours the status
/// box by this, so "applied" is unmistakable from "idle" and "not applied yet".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StatusKind {
    Active,
    Neutral,
    Attention,
}

/// The one-line status text + its severity for an [`ExclusiveDisplay`]. Pure, so the
/// applied-vs-idle-vs-pending mapping is unit-tested without a live device.
fn exclusive_status(display: &ExclusiveDisplay) -> (String, StatusKind) {
    use crate::views::signal_path::output_api;
    match display {
        // Name the backend even in shared mode, so the output API is always visible.
        ExclusiveDisplay::Shared => (
            format!(
                "{} · {}",
                output_api(),
                t!("settings.exclusiveStatusShared")
            ),
            StatusKind::Neutral,
        ),
        ExclusiveDisplay::Active(fmt) => (
            format!("{} · {fmt}", t!("settings.exclusiveBitPerfect")),
            StatusKind::Active,
        ),
        ExclusiveDisplay::FellBack(reason) => (
            format!("{}: {reason}", t!("settings.exclusiveFellBackShort")),
            StatusKind::Attention,
        ),
        ExclusiveDisplay::Stopped(reason) => (
            format!("{}: {reason}", t!("settings.exclusiveStopped")),
            StatusKind::Attention,
        ),
        ExclusiveDisplay::Pending => (
            t!("settings.exclusivePending").to_string(),
            StatusKind::Attention,
        ),
        // Neutral, not Attention: nothing is wrong and there is nothing to fix,
        // this platform simply has no bit-perfect path yet.
        ExclusiveDisplay::Unsupported => (
            format!("{} · {}", output_api(), t!("settings.exclusiveUnsupported")),
            StatusKind::Neutral,
        ),
    }
}

fn exclusive_card(s: &State, p: &Palette) -> El {
    // A dot + one-line status describing what is ACTUALLY happening. When exclusive
    // was requested but isn't active, the host status carries the real reason (device
    // in use, no exclusive format, …), far more useful than a generic message.
    let (status, kind) = exclusive_status(&exclusive_display(
        soul_player_host::EXCLUSIVE_SUPPORTED,
        s.exclusive,
        s.signal_path,
        s.host.exclusive_status(),
    ));
    // Colour the dot + the status box by severity so the current state reads at a
    // glance: Active is a filled-tint "working" box, Neutral is a plain shared box,
    // Attention (pending / fell back / stopped) is an accent box that draws the eye.
    let (dot, box_fill, box_fg) = match kind {
        StatusKind::Active => (p.primary, p.primary.alpha(0.16), p.primary),
        StatusKind::Neutral => (p.primary, p.muted, p.text_secondary),
        StatusKind::Attention => (p.accent, p.accent.alpha(0.16), p.accent),
    };
    // The status box and strict toggle sit at the card's full width below the header
    // (no indent under the icon), so a long status keeps its room on a narrow card.
    let indent = space::NONE;
    let mut el = card("sp-stage-exclusive", p)
        .child(stage_header(
            dot,
            &icons::SETTINGS,
            t!("player.signalPath.exclusive").to_string(),
            Some(t!("settings.exclusiveDesc").to_string()),
            Some(exclusive_toggle(s.exclusive, p)),
            false,
            p,
        ))
        .child(
            // Indent the status box under the dot+icon so it lines up with the title.
            row().w_full().pl(indent).child(
                row()
                    .key("sp-stage-exclusive-status")
                    .grow(1.0)
                    .padding(space::SM)
                    .radius(radius::SM)
                    .fill(box_fill)
                    .child(
                        text(status)
                            .font(type_::BODY)
                            .color(box_fg)
                            .grow(1.0)
                            .wrap(),
                    ),
            ),
        );
    // Strict (exclusive-or-stop) is a sub-option, only shown when exclusive is on.
    if s.exclusive {
        el = el.child(
            row()
                .w_full()
                .pl(indent)
                .center_y()
                .gap(space::SM)
                .child(
                    text(t!("settings.exclusiveStrict").to_string())
                        .font(type_::CAPTION)
                        .color(p.text_secondary)
                        .grow(1.0)
                        .wrap(),
                )
                .child(strict_toggle(s.exclusive_strict, p)),
        );
    }
    el
}

/// The Exclusive on/off switch (a filled pill), persisted via [`set_exclusive`].
/// Filled `primary` when on, muted when off, matching the nav show/hide toggles.
///
/// Inert and dimmed where the build has no exclusive backend: flipping it there
/// can only produce shared output, or, with strict on, no playback at all, so
/// offering a live switch would be a trap rather than a feature.
fn exclusive_toggle(on: bool, p: &Palette) -> El {
    let supported = soul_player_host::EXCLUSIVE_SUPPORTED;
    let el = el()
        .key("exclusive-toggle")
        .role("button")
        .label(t!("player.signalPath.exclusive").to_string())
        .focusable(supported)
        .padding(space::SM)
        .radius(radius::SM)
        .fill(if on { p.primary } else { p.muted })
        .child(
            text(if on {
                t!("settings.exclusiveOn").to_string()
            } else {
                t!("settings.exclusiveOff").to_string()
            })
            .color(if on { p.bg } else { p.fg }),
        );
    if !supported {
        return el.opacity(fx::DISABLED);
    }
    el.cursor(Cursor::Pointer)
        .on_press(move |s: &mut State| set_exclusive(s, !s.exclusive))
}

/// The strict (exclusive-or-stop) on/off switch, a smaller pill, persisted via
/// [`set_exclusive_strict`]. Filled `accent` when on (it's a stop-rather-than-fallback
/// stance, not a clean-pass), muted when off.
fn strict_toggle(on: bool, p: &Palette) -> El {
    el().key("exclusive-strict-toggle")
        .role("button")
        .label(t!("settings.exclusiveStrict").to_string())
        .focusable(true)
        .padding(space::XS)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .fill(if on { p.accent } else { p.muted })
        .child(
            text(if on {
                t!("settings.exclusiveOn").to_string()
            } else {
                t!("settings.exclusiveOff").to_string()
            })
            .font(type_::LABEL)
            .color(if on { p.bg } else { p.fg }),
        )
        .on_press(move |s: &mut State| set_exclusive_strict(s, !s.exclusive_strict))
}

// ── Signal-path pipeline (Settings → Audio is laid out AS the pipeline) ───────
//
// The whole Audio page is the signal path: one card per stage, Source →
// ReplayGain → Resample → DSP/EQ → Output → Exclusive, connected by flow arrows,
// each with a Roon-style quality dot (primary = clean/lossless pass, accent = a
// stage that processes the signal). foobar2000's chain order: Decoder →
// ReplayGain → DSP (resample/EQ) → Output.

/// Stage-card header: quality dot + stage icon + title (+ optional description and
/// trailing control). `dim` greys a not-yet-built stage. Shared by every stage
/// card so the pipeline reads consistently.
fn stage_header(
    dot: Color,
    glyph: &'static Icon,
    title: String,
    desc: Option<String>,
    trailing: Option<El>,
    dim: bool,
    p: &Palette,
) -> El {
    let dot_c = if dim { p.border } else { dot };
    let icon_c = if dim { p.text_secondary } else { dot };
    let title_c = if dim { p.text_secondary } else { p.fg };
    let mut titles = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(space::XXS)
        .child(text(title).font(type_::TITLE).color(title_c).wrap());
    if let Some(d) = desc {
        titles = titles.child(text(d).font(type_::CAPTION).color(p.text_secondary).wrap());
    }
    let mut h = row()
        .w_full()
        .center_y()
        .gap(space::SM)
        .child(el().w(8.0).h(8.0).radius(radius::FULL).fill(dot_c))
        .child(icon(glyph, 18.0).color(icon_c))
        .child(titles);
    if let Some(t) = trailing {
        h = h.child(t);
    }
    h
}

/// A flow arrow between two stage cards, a centered down-chevron showing the
/// signal moving from one card into the next.
fn pipeline_arrow(p: &Palette) -> El {
    // A vertical "wire" running card-to-card (the column around it has gap 0, so the
    // stubs meet both cards' edges) with a flow chevron riding on it, the signal
    // visibly travels from one stage into the next.
    col()
        .w_full()
        .items_center()
        .child(el().w(2.0).h(10.0).fill(p.primary.alpha(0.3)))
        .child(icon(&icons::CHEVRON_DOWN, 14.0).color(p.primary.alpha(0.75)))
        .child(el().w(2.0).h(10.0).fill(p.primary.alpha(0.3)))
}

/// A read-only stage card (Source, Resample): header + its current value.
fn readout_card(
    key: &str,
    glyph: &'static Icon,
    title: String,
    value: String,
    dot: Color,
    p: &Palette,
) -> El {
    card(key, p)
        .child(stage_header(dot, glyph, title, None, None, false, p))
        .child(
            // The value sits on its own line below the header at the card's full
            // width (no indent under the icon), so a long readout keeps its room on
            // a narrow card.
            row().w_full().child(
                text(value)
                    .font(type_::BODY)
                    .color(p.fg)
                    .grow(1.0)
                    .min_w(0.0)
                    .wrap(),
            ),
        )
}

/// "Uninstall Soul Audio Player": what it removes, and the (destructive-looking)
/// button that opens the confirmation (`uninstall_overlay` in main).
fn uninstall_card(p: &Palette) -> El {
    card("uninstall", p)
        .child(heading(
            t!("uninstall.title").to_string(),
            t!("uninstall.desc").to_string(),
            p,
        ))
        .child(
            row().child(
                el().key("uninstall-open")
                    .role("button")
                    .label(t!("uninstall.button").to_string())
                    .focusable(true)
                    .padding(space::MD)
                    .radius(radius::MD)
                    .fill(p.bg)
                    .border(1.0, p.danger)
                    .center()
                    .cursor(Cursor::Pointer)
                    .child(text(t!("uninstall.button").to_string()).color(p.danger))
                    .on_press(|s: &mut crate::State| s.uninstall_confirm = true),
            ),
        )
}

/// The About card's support actions: reveal the log folder, or open a pre-filled
/// GitHub issue carrying version + OS + a redacted recent-log tail. Both run off
/// the UI thread, launching the file manager or browser can block briefly, and
/// nothing is sent until the user submits GitHub's web form.
fn support_row(p: &Palette) -> El {
    row()
        .gap(space::SM)
        // Wrap to a second line in longer locales (e.g. Spanish) instead of
        // overflowing the card width.
        .flex_wrap()
        .child(
            support_button(
                "open-logs",
                t!("settings.openLogs").to_string(),
                &icons::FOLDER,
                p,
            )
            .on_press(|_s: &mut State| {
                std::thread::spawn(|| match crate::logging::log_dir() {
                    Some(dir) => {
                        if let Err(e) = open::that(&dir) {
                            tracing::error!("open logs folder failed: {e}");
                        }
                    }
                    None => tracing::warn!("no log directory to open"),
                });
            }),
        )
        .child(
            support_button(
                "report-problem",
                t!("settings.reportProblem").to_string(),
                &icons::GITHUB,
                p,
            )
            .on_press(|s: &mut State| {
                // Read state now; do the file read + browser launch off-thread.
                let device = s.output_device.clone();
                std::thread::spawn(move || crate::report::open_issue(device));
            }),
        )
        .child(
            support_button(
                "star-repo",
                t!("settings.starRepo").to_string(),
                &icons::STAR,
                p,
            )
            .on_press(|_s: &mut State| {
                std::thread::spawn(|| {
                    let url = format!("https://github.com/{}", crate::report::ISSUE_REPO);
                    if let Err(e) = open::that(&url) {
                        tracing::error!("open repository failed: {e}");
                    }
                });
            }),
        )
}

/// About: the running version and the support actions (report a problem / open
/// logs / star). Updates have their own category ([`updates_card`]).
fn about_card(p: &Palette) -> El {
    card("about", p)
        .child(heading(
            t!("settings.about").to_string(),
            t!("settings.aboutDesc").to_string(),
            p,
        ))
        .child(
            text(t!("settings.version", version => env!("CARGO_PKG_VERSION")).to_string())
                .color(p.text_secondary),
        )
        .child(support_row(p))
}

// ── Updates ──────────────────────────────────────────────────────────────────

/// The one-line status of the update flow (see `updater::UpdateStatus`).
pub(crate) fn update_status_text(s: &State) -> String {
    use crate::updater::UpdateStatus as U;
    if !s.update.supported {
        // A package-managed install is not "updates off", it updates through
        // apt / dnf / flatpak, and saying so is the difference between a user
        // who knows what to do and one who files a bug.
        return if s.update.needs_move {
            t!("settings.updatesNeedMove").to_string()
        } else if s.update.managed_elsewhere {
            t!("settings.updatesViaPackageManager").to_string()
        } else {
            t!("settings.updatesUnavailable").to_string()
        };
    }
    match &s.update.status {
        U::Idle => t!("settings.updateNotChecked").to_string(),
        U::Checking => t!("settings.updateChecking").to_string(),
        U::UpToDate => t!("settings.upToDate").to_string(),
        U::Available(f) if f.switch_to_native => t!("settings.nativeAvailable").to_string(),
        U::Downloading(f) if f.switch_to_native => t!("settings.nativeDownloading").to_string(),
        U::Ready(f) if f.switch_to_native => t!("settings.nativeReady").to_string(),
        U::Available(f) => t!("settings.updateAvailable", version => f.version).to_string(),
        U::Downloading(f) => t!("settings.updateDownloading", version => f.version).to_string(),
        U::Ready(f) => t!("settings.updateReady", version => f.version).to_string(),
        U::Restarting(v) => t!("settings.updateRestarting", version => v).to_string(),
        // The raw error is in the log; the page says what it means for the user.
        U::Failed(e) if e.to_lowercase().contains("signature") => {
            t!("settings.updateFailedSignature").to_string()
        }
        U::Failed(_) => t!("settings.updateFailed").to_string(),
    }
}

/// Release notes as display lines: `(is_heading, text)`. Markdown-ish bullets
/// (`-`, `*`, `•`) become "• item"; `#` headings and short non-bullet lines that
/// introduce bullets ("New", "Fixed") are headings; anything else is prose.
pub(crate) fn release_note_lines(notes: &str) -> Vec<(bool, String)> {
    let lines: Vec<&str> = notes
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let bullet = |l: &str| -> Option<String> {
        ["- ", "* ", "• "]
            .iter()
            .find_map(|p| l.strip_prefix(p))
            .map(|rest| format!("• {}", rest.trim()))
    };
    lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            if let Some(b) = bullet(l) {
                (false, b)
            } else if l.starts_with('#') {
                (true, l.trim_start_matches('#').trim().to_string())
            } else {
                let intro = l.chars().count() <= 40
                    && lines.get(i + 1).is_some_and(|n| bullet(n).is_some());
                (intro, (*l).to_string())
            }
        })
        .collect()
}

/// How many release-note lines show before the "Show more" toggle collapses the rest.
const RELEASE_NOTES_CAP: usize = 6;

/// The release-note lines to SHOW, and whether a Show more / Show less toggle is needed,
/// given the full `lines`, whether the section is `expanded`, and the collapsed `cap`.
/// Collapsed shows the first `cap` lines; a toggle is offered only when there are more than
/// `cap`. Expanded shows them all. Pure, so the cap / toggle rule is unit-tested without a
/// `Runtime` (the view just renders what this returns).
fn release_notes_view(
    lines: &[(bool, String)],
    expanded: bool,
    cap: usize,
) -> (&[(bool, String)], bool) {
    let show_toggle = lines.len() > cap;
    let shown = if expanded || !show_toggle {
        lines
    } else {
        &lines[..cap]
    };
    (shown, show_toggle)
}

/// "Last checked …", coarse and relative (no clock/timezone dependency).
pub(crate) fn last_checked_text(since: std::time::Duration) -> String {
    let mins = since.as_secs() / 60;
    if mins < 1 {
        t!("settings.lastCheckedNow").to_string()
    } else if mins < 60 {
        t!("settings.lastCheckedMinutes", n => mins).to_string()
    } else {
        t!("settings.lastCheckedHours", n => mins / 60).to_string()
    }
}

/// Updates: the installed version, where the update flow stands, its release
/// notes, and the actions, "Check Now" and, with a newer release on offer,
/// "Install & Restart".
fn updates_card(s: &State, p: &Palette) -> El {
    use crate::updater::UpdateStatus as U;
    let mut c = card("updates", p)
        .child(heading(
            t!("settings.updates").to_string(),
            t!("settings.updatesDesc").to_string(),
            p,
        ))
        .child(
            text(t!("settings.version", version => env!("CARGO_PKG_VERSION")).to_string())
                .font(type_::LABEL.mono())
                .color(p.text_secondary),
        );
    let mut status = col().key("update-status").gap(space::XXS).child(
        text(update_status_text(s))
            .font(type_::ITEM)
            .color(p.fg)
            .wrap(),
    );
    if s.update.supported
        && let Some(at) = s.update.last_checked
    {
        status = status.child(
            text(last_checked_text(at.elapsed()))
                .font(type_::CAPTION)
                .color(p.text_secondary),
        );
    }
    c = c.child(status);
    if let (U::Downloading(_), Some(pr)) = (&s.update.status, &s.update.progress) {
        c = c.child(download_progress(pr, p));
    }
    if let Some(notes) = s.update.status.found().and_then(|f| f.notes.clone()) {
        // Collapsed to the first `RELEASE_NOTES_CAP` lines, with a Show more / Show less
        // toggle (keyed `update-notes-toggle`) when there are more; a short note shows in
        // full with no toggle. Mirrors the artist Top-Songs expander.
        let lines = release_note_lines(&notes);
        let (shown, show_toggle) =
            release_notes_view(&lines, s.update_notes_expanded, RELEASE_NOTES_CAP);
        let mut notes_col = col()
            .key("update-notes")
            .gap(space::XS)
            .padding(space::MD)
            .radius(radius::MD)
            .fill(p.muted)
            .child(
                text(t!("settings.releaseNotes").to_string())
                    .font(type_::SECTION)
                    .color(p.text_secondary),
            )
            .children(shown.iter().map(|(heading, line)| {
                if *heading {
                    text(line.clone())
                        .font(type_::LABEL)
                        .color(p.text_secondary)
                        .wrap()
                } else {
                    text(line.clone()).font(type_::BODY).color(p.fg).wrap()
                }
            }));
        if show_toggle {
            let label = if s.update_notes_expanded {
                t!("settings.showLess")
            } else {
                t!("settings.showMore")
            };
            notes_col = notes_col.child(
                // A plain accent text link (no fill), hugging its text, same affordance as
                // the artist Top-Songs toggle.
                row().child(
                    el().key("update-notes-toggle")
                        .role("button")
                        .label(label.to_string())
                        .focusable(true)
                        .py(space::XS)
                        .cursor(Cursor::Pointer)
                        .child(text(label.to_string()).font(type_::ITEM).color(p.accent))
                        .on_press(|st: &mut State| {
                            st.update_notes_expanded = !st.update_notes_expanded;
                        }),
                ),
            );
        }
        c = c.child(notes_col);
    }
    if !s.update.supported {
        return c;
    }
    let busy = matches!(
        s.update.status,
        U::Checking | U::Downloading(_) | U::Restarting(_)
    );
    let mut actions = row().gap(space::SM).flex_wrap().center_y();
    if let Some(f) = s.update.status.found().filter(|_| !busy) {
        let label = if f.switch_to_native {
            t!("settings.switchToNative").to_string()
        } else {
            t!("settings.installRestart").to_string()
        };
        actions = actions.child(
            el().key("install-update")
                .role("button")
                .label(label.clone())
                .focusable(true)
                .padding(space::MD)
                .radius(radius::MD)
                .fill(p.primary)
                .center()
                .cursor(Cursor::Pointer)
                .child(text(label).color(p.bg))
                .on_press(crate::updater::install_now),
        );
    }
    if !busy {
        actions = actions.child(
            support_button(
                "check-updates",
                t!("settings.checkNow").to_string(),
                &icons::REFRESH,
                p,
            )
            // Re-collapse the notes so a newly found version starts collapsed, not inheriting
            // the prior release's expanded state.
            .on_press(|st: &mut State| {
                st.update_notes_expanded = false;
                crate::updater::check_now(st);
            }),
        );
    }
    c.child(actions)
}

/// The download bar under "Downloading version …": a determinate bar when the
/// size is known (an accessible progressbar), then "12.3 MB of 45.6 MB" and
/// "42 % · 2.1 MB/s · about 20 s left" once there's a speed to go on.
fn download_progress(pr: &crate::updater::DownloadProgress, p: &Palette) -> El {
    let frac = pr.fraction();
    let mut bar = el()
        .key("update-progress-bar")
        .role("progressbar")
        .label(t!("settings.downloadProgress").to_string())
        .w_full()
        .h(BAR_H)
        .radius(BAR_H * 0.5)
        .fill(p.muted)
        .clip_soft(0.0);
    if let Some(f) = frac {
        let pct = (f * 100.0).floor();
        bar = bar
            .range_value(f64::from(f), 0.0, 1.0)
            .a11y_value(format!("{pct}%"))
            .child(
                el().key("update-progress-fill")
                    .h_full()
                    .w_frac(f)
                    .radius(BAR_H * 0.5)
                    .fill(p.primary),
            );
    }
    let size = match pr.total {
        Some(total) => t!(
            "settings.downloadSize",
            done => format_size(pr.done),
            total => format_size(total)
        )
        .to_string(),
        None => format_size(pr.done),
    };
    let mut detail: Vec<String> = Vec::new();
    if let Some(f) = frac {
        let pct = (f * 100.0).floor();
        // "42 %" in German, Spanish and Czech; "42%" elsewhere.
        detail.push(if matches!(&*rust_i18n::locale(), "de" | "es" | "cs") {
            format!("{pct}\u{a0}%")
        } else {
            format!("{pct}%")
        });
    }
    if let Some(rate) = pr.rate.filter(|&r| r >= 1.0) {
        detail.push(t!("settings.downloadSpeed", rate => format_size(rate as u64)).to_string());
    }
    if let Some(secs) = pr.seconds_left().filter(|_| frac.is_some_and(|f| f < 1.0)) {
        detail.push(if secs < 60 {
            t!("settings.downloadSecondsLeft", n => secs.max(1)).to_string()
        } else {
            t!("settings.downloadMinutesLeft", n => secs.div_ceil(60)).to_string()
        });
    }
    col()
        .key("update-progress")
        .w_full()
        .gap(space::XS)
        .child(bar)
        .child(
            row()
                .gap(space::SM)
                .flex_wrap()
                .child(
                    text(size)
                        .key("update-progress-size")
                        .font(type_::CAPTION.mono())
                        .color(p.text_secondary),
                )
                .child(el().grow(1.0))
                .child(
                    text(detail.join(" · "))
                        .key("update-progress-detail")
                        .font(type_::CAPTION.mono())
                        .color(p.text_secondary),
                ),
        )
}

/// The download bar's thickness.
const BAR_H: f32 = 6.0;

/// A byte count for people: "850 KB", "12.3 MB", with the locale's decimal
/// separator (a comma in German, Spanish and Czech).
pub(crate) fn format_size(bytes: u64) -> String {
    let comma = matches!(&*rust_i18n::locale(), "de" | "es" | "cs");
    let s = if bytes < 1_000_000 {
        format!("{} KB", bytes.div_ceil(1000))
    } else if bytes < 1_000_000_000 {
        format!("{:.1} MB", bytes as f64 / 1e6)
    } else {
        format!("{:.2} GB", bytes as f64 / 1e9)
    };
    if comma { s.replace('.', ",") } else { s }
}

/// Automatic updates: the two switches. Checking is on by default; installing
/// on its own is opt-in, and even then waits until the user quits.
fn automatic_updates_card(s: &State, p: &Palette) -> El {
    card("automatic-updates", p)
        .child(heading(
            t!("settings.automaticUpdates").to_string(),
            t!("settings.automaticUpdatesDesc").to_string(),
            p,
        ))
        .child(switch_row(
            "auto-check",
            t!("settings.autoCheck").to_string(),
            t!("settings.autoCheckDesc").to_string(),
            s.update.auto_check,
            true,
            |s: &mut State| {
                let on = !s.update.auto_check;
                crate::updater::set_auto_check(s, on);
            },
            p,
        ))
        .child(switch_row(
            "auto-install",
            t!("settings.autoInstall").to_string(),
            t!("settings.autoInstallDesc").to_string(),
            s.update.auto_install,
            true,
            |s: &mut State| {
                let on = !s.update.auto_install;
                crate::updater::set_auto_install(s, on);
            },
            p,
        ))
}

/// A labelled on/off setting: title + description on the left, an On/Off pill on
/// the right (the same pill as the loudness-columns switch). Keys:
/// `<key>-row` and `<key>-toggle`.
fn switch_row(
    key: &str,
    title: String,
    desc: String,
    on: bool,
    interactive: bool,
    toggle: fn(&mut State),
    p: &Palette,
) -> El {
    // The on/off pill. When NOT `interactive` (a sub-setting gated by a master toggle that is
    // currently off), it renders INERT + dimmed: no press handler, so a press can't silently flip
    // a hidden stored preference with no visible change; not focusable; no pointer cursor. That
    // reads as "unavailable until the master is on" rather than a live control.
    let pill = el()
        .key(format!("{key}-toggle"))
        .role("switch")
        .label(title.clone())
        .padding(space::SM)
        .radius(radius::SM)
        .fill(if on { p.primary } else { p.muted })
        .child(
            text(if on {
                t!("settings.on").to_string()
            } else {
                t!("settings.off").to_string()
            })
            .color(if on { p.bg } else { p.fg }),
        );
    let pill = if interactive {
        pill.focusable(true)
            .cursor(Cursor::Pointer)
            .on_press(toggle)
    } else {
        pill.opacity(fx::DISABLED)
    };
    row()
        .key(format!("{key}-row"))
        .center_y()
        .gap(space::SM)
        .flex_wrap()
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(space::XXS)
                .child(text(title).font(type_::ITEM).color(p.fg))
                .child(
                    text(desc)
                        .font(type_::CAPTION)
                        .color(p.text_secondary)
                        .wrap(),
                ),
        )
        .child(pill)
}

// ── Keyboard shortcuts ───────────────────────────────────────────────────────

/// The **Keyboard** category pane (mirrors the original Soul Audio Player's Keyboard
/// settings tab), now **editable**: a heading over a card listing every rebindable
/// playback shortcut, each an action label on the left and its current chord in a pill
/// on the right. Clicking a pill arms that row to "listen" for a new key (the next press
/// in `handle_key` is captured); a changed row grows a per-row reset, a clashing key is
/// refused with a note, and a "Reset all" restores the defaults. The pills show the
/// live binding via `Chord::label_on` (so they track the real `handle_key` table), and
/// the action labels are localized.
fn keyboard_settings(s: &State, p: &Palette) -> El {
    let platform = rune::KeyPlatform::current();
    let mut list = card("settings-keyboard-card", p);
    // The actions are ordered by category; a heading leads each group so, e.g., the
    // Manager's Undo / Redo sit under their own "Metadata Manager" section.
    let mut cat: Option<crate::shortcuts::ShortcutCategory> = None;
    for action in crate::shortcuts::ShortcutAction::ALL {
        if cat != Some(action.category()) {
            cat = Some(action.category());
            list = list.child(
                text(t!(action.category().label_key()).to_string())
                    .key(format!("kbd-section-{}", action.category().label_key()))
                    .font(type_::LABEL)
                    .color(p.text_secondary)
                    .pt(space::MD),
            );
        }
        let capturing = s.kbd_capturing == Some(action);
        // One pill per bound chord. An action can hold several (for example Back is Escape
        // and Backspace); each pill shows its label, and, when the action has more than one,
        // a small remove (x) so a single binding can be dropped without resetting the row.
        let chords = s.shortcuts.chords(action);
        let removable = chords.len() > 1;
        let mut right = row().center_y().gap(space::SM);
        for (i, chord) in chords.iter().enumerate() {
            let chord = *chord;
            let mut pill = row()
                .key(format!("kbd-chord-{}-{}", action.id(), i))
                .center_y()
                .gap(space::XS)
                .px(space::SM)
                .py(space::XS)
                .radius(radius::SM)
                .fill(p.muted)
                .child(
                    text(chord.label_on(platform))
                        .font(type_::CAPTION.mono())
                        .color(p.text_secondary),
                );
            if removable {
                pill = pill.child(
                    el().key(format!("kbd-remove-{}-{}", action.id(), i))
                        .role("button")
                        .label(t!("settings.kbdRemoveKey").to_string())
                        .help(t!("settings.kbdRemoveKey").to_string())
                        .focusable(true)
                        .cursor(Cursor::Pointer)
                        .child(icon(&icons::X, 11.0).color(p.text_secondary))
                        .on_press(move |st: &mut State| crate::remove_keybind(st, action, chord)),
                );
            }
            right = right.child(pill);
        }
        // The "add key" button arms the row to listen for one more chord; while listening it
        // reads "Press a key…" and lights up (the next press in `handle_key` is captured and
        // appended, not overwriting the existing binding(s)).
        let (add_fill, add_fg, add_text) = if capturing {
            (
                p.primary.alpha(0.18),
                p.primary,
                t!("settings.kbdListening").to_string(),
            )
        } else {
            (
                p.muted,
                p.text_secondary,
                t!("settings.kbdAddKey").to_string(),
            )
        };
        right = right.child(
            text(add_text)
                .font(type_::CAPTION.mono())
                .color(add_fg)
                .px(space::SM)
                .py(space::XS)
                .radius(radius::SM)
                .fill(add_fill)
                .key(format!("kbd-add-{}", action.id()))
                .role("button")
                .label(t!("settings.kbdAddKey").to_string())
                .help(t!("settings.kbdAddKey").to_string())
                .focusable(true)
                .cursor(Cursor::Pointer)
                .on_press(move |st: &mut State| crate::start_kbd_capture(st, action)),
        );
        // A changed row grows a reset-to-default affordance (circular-arrow icon button),
        // with an explicit size so it is a solid, separated hit target next to the pills.
        if !s.shortcuts.is_default(action) {
            right = right.child(
                el().key(format!("kbd-reset-{}", action.id()))
                    .role("button")
                    .label(t!("settings.kbdReset").to_string())
                    .help(t!("settings.kbdReset").to_string())
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .size(26.0, 22.0)
                    .radius(radius::SM)
                    .fill(p.muted)
                    .center()
                    .child(icon(&icons::REFRESH, 13.0).color(p.text_secondary))
                    .on_press(move |st: &mut State| crate::reset_keybind(st, action)),
            );
        }
        list = list.child(
            // Wrap rather than justify_between: a grow spacer pushes the chord
            // pills to the trailing edge on one line, but when the label + pills
            // don't fit (a long locale, two redo pills) the pills wrap below the
            // label instead of running off the card edge.
            row()
                .key(format!("kbd-row-{}", action.id()))
                .center_y()
                .gap(space::SM)
                .flex_wrap()
                .py(space::SM)
                .child(text(t!(action.label_key()).to_string()).color(p.fg))
                .child(
                    el().key(format!("kbd-row-spacer-{}", action.id()))
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(right),
        );
    }
    let mut pane = col()
        .key("settings-keyboard-pane")
        .gap(space::LG)
        .child(heading(
            t!("settings.keyboardShortcuts").to_string(),
            t!("settings.keyboardShortcutsDesc").to_string(),
            p,
        ));
    // A refused rebind (the key was already taken) leaves a note naming the owner.
    if let Some((_, other)) = s.kbd_conflict {
        pane = pane.child(
            text(t!("settings.kbdConflict", action => t!(other.label_key())).to_string())
                .font(type_::CAPTION)
                .color(p.accent)
                .key("kbd-conflict"),
        );
    }
    pane = pane.child(list);
    // "Reset all to defaults", only once something has actually changed.
    if !s.shortcuts.all_default() {
        pane = pane.child(
            row().justify_end().child(
                text(t!("settings.kbdResetAll").to_string())
                    .font(type_::LABEL)
                    .color(p.text_secondary)
                    .px(space::SM)
                    .py(space::XS)
                    .radius(radius::SM)
                    .fill(p.muted)
                    .key("kbd-reset-all")
                    .role("button")
                    .label(t!("settings.kbdResetAll").to_string())
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .on_press(crate::reset_all_keybinds),
            ),
        );
    }
    pane
}

// ── Page ─────────────────────────────────────────────────────────────────────

thread_local! {
    /// Thumb geometry for the Settings scroll viewport: written each frame by the
    /// viewport's `on_scroll_offset` and read by the thumb's `live_rect`, so the
    /// bar follows the scroll in the same frame without re-running the view. One
    /// per render thread (there is a single Settings viewport at a time).
    static SETTINGS_SCROLL_THUMB: Live<[f32; 4]> = Live::new([0.0; 4]);
}

/// cards centred and width-capped on the right (mirroring the original's
/// `max-w-4xl mx-auto`), scrollable with a themed scrollbar.
pub fn settings_page(s: &State, p: &Palette, cx: &Cx<State>, vp: crate::ui::Viewport) -> El {
    let mobile = vp.is_mobile();
    let content = match s.settings_tab {
        SettingsTab::Appearance => col()
            .key("settings-content")
            .gap(space::LG)
            .child(theme_section_card(s, p, cx.system_dark()))
            .child(appearance_card(s, p))
            .child(behavior_card(s, p))
            .child(navigation_card(s, p))
            .child(language_card(s, p)),
        SettingsTab::MusicData => {
            let mut c = col()
                .key("settings-content")
                .gap(space::LG)
                .child(music_data_card(s, p))
                .child(history::listening_history_card(s, p))
                .child(radio::radio_card(s, p))
                .child(metadata::metadata_card(s, p));
            // The Missing files card only shows when something is actually missing,
            // so the Sources page stays uncluttered on a healthy library.
            if !s.missing.is_empty() {
                c = c.child(missing_files_card(s, p));
            }
            c.child(managed_library_card(s, p))
        }
        SettingsTab::Audio => audio_pipeline(s, p, cx, mobile),
        SettingsTab::Keyboard => keyboard_settings(s, p),
        SettingsTab::Updates => col()
            .key("settings-content")
            .gap(space::LG)
            .child(updates_card(s, p))
            .child(automatic_updates_card(s, p)),
        SettingsTab::About => col()
            .key("settings-content")
            .gap(space::LG)
            .child(about_card(p))
            .child(uninstall_card(p)),
    };
    // Padding lives INSIDE the scroll viewport (no fixed dead gap above the first
    // card; the bottom margin travels with the content). The top inset is `LG`,
    // the same as the category rail and the main sidebar's nav, so the first card
    // lines up with the first rail item and the first nav item.
    let inner = content
        .w_full()
        .max_w(CONTENT_MAX_W)
        // Trim the side padding on a mobile pane so cards get the width back.
        .px(if mobile { space::MD } else { space::XL })
        .pt(space::LG)
        .pb(space::XXL);
    // One Live carries the thumb geometry from the viewport's scroll callback to
    // the thumb element in the same frame.
    let thumb = SETTINGS_SCROLL_THUMB.with(|t| t.clone());
    // The scroll VIEWPORT fills the whole body (so its scrollbar sits at the
    // window's far-right edge, not floating at the content column's edge);
    // `items_center` centers the `max_w`-capped content column within it, so
    // every tab's cards share one consistent width and a centered position
    // even when the window is wider than the column.
    let body = row()
        .key("settings-body")
        .grow(1.0)
        .min_h(0.0)
        .child(scrollbar::attach(
            col()
                .key("settings-scroll")
                .grow(1.0)
                .min_h(0.0)
                .items_center()
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                // Fade the top/bottom edges as content runs under them.
                .scroll_edge_fade(20.0)
                .child(inner),
            "settings-scroll",
            &thumb,
            "settings-scrollbar",
            p,
        ));
    // Desktop: a fixed category rail beside the scrolling content. Mobile: the
    // categories ride a horizontal tab strip ABOVE the content (a `col`), so the
    // content gets the full narrow width instead of ~96px beside the 184px rail.
    if mobile {
        col()
            .key("settings")
            .grow(1.0)
            .min_h(0.0)
            .child(category_nav(s, p, true))
            .child(body)
    } else {
        row()
            .key("settings")
            .grow(1.0)
            .min_h(0.0)
            .child(category_nav(s, p, false))
            .child(body)
    }
}

// ── Organize modal (the "Add music → organize" apply flow) ───────────────────

/// Min / max width of the centered organize card, so it reads as a dialog on a
/// wide window and still fits a cramped one.
const ORGANIZE_CARD_MIN_W: f32 = 320.0;
const ORGANIZE_CARD_MAX_W: f32 = 460.0;

/// The shared surface of the organize modal card: a rounded, bordered panel on
/// the card colour, width-bounded so a long path truncates rather than overflows.
fn organize_card(p: &Palette) -> El {
    col()
        .key("organize-card")
        .focus_group()
        .fill(p.card)
        .radius(radius::LG)
        .border_sides([1.0; 4], p.border)
        .padding(space::XL)
        .gap(space::LG)
        .min_w(ORGANIZE_CARD_MIN_W)
        .max_w(ORGANIZE_CARD_MAX_W)
}

/// A modal title line (wraps so a longer locale reflows instead of overflowing).
fn organize_title(title: String, p: &Palette) -> El {
    text(title).font(type_::HEADING).color(p.fg).wrap()
}

/// One organize-modal action button (Confirm / Cancel / Close), mirroring
/// `theme_button`'s selected/idle fill; `primary` tints it as the affirmative
/// action.
fn organize_button(
    key: &str,
    label: String,
    primary: bool,
    p: &Palette,
    on_press: fn(&mut State),
) -> El {
    el().key(key.to_string())
        .role("button")
        .label(label.clone())
        .focusable(true)
        .padding(space::SM)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .fill(if primary { p.primary } else { p.muted })
        .child(text(label).color(if primary { p.bg } else { p.fg }))
        .on_press(on_press)
}

/// How many left-in-place albums the Confirm modal lists before "and N more".
const LEFT_SHOWN: usize = 5;

/// The localized reason an album's side files stay in place.
fn left_reason(r: organize::SideFilesLeft) -> String {
    use organize::SideFilesLeft::{
        AtSourceRoot, AudioConflict, NoAlbumFolder, NoSourceRoot, PartialSelection,
        SharedAlbumRoot, SplitAlbumFolders,
    };
    match r {
        SharedAlbumRoot => t!("settings.organizeLeftShared"),
        NoAlbumFolder => t!("settings.organizeLeftNoAlbumFolder"),
        AtSourceRoot => t!("settings.organizeLeftAtSourceRoot"),
        NoSourceRoot => t!("settings.organizeLeftNoSourceRoot"),
        AudioConflict => t!("settings.organizeLeftAudioConflict"),
        PartialSelection => t!("settings.organizeLeftPartialSelection"),
        SplitAlbumFolders => t!("settings.organizeLeftSplitAlbumFolders"),
        // `SideFilesLeft` is non-exhaustive: a newer core reason reads generically.
        _ => t!("settings.organizeLeftOther"),
    }
    .to_string()
}

/// The Confirm modal's list of albums whose side files stay behind (`None` when
/// none): one row per album (name, count, reason) with a few of its file names.
fn organize_left_list(left: &[organize_job::LeftAlbum], p: &Palette) -> Option<El> {
    if left.is_empty() {
        return None;
    }
    let mut c = col().key("organize-left").w_full().gap(space::XXS).child(
        text(t!("settings.organizeLeftTitle").to_string())
            .font(type_::CAPTION)
            .color(p.text_secondary),
    );
    for (i, l) in left.iter().take(LEFT_SHOWN).enumerate() {
        let row_text = t!(
            "settings.organizeLeftRow",
            folder => l.folder,
            files => tn("settings.organizeFileCount", l.files),
            reason => left_reason(l.reason)
        );
        c = c.child(
            text(row_text.to_string())
                .key(format!("organize-left-{i}"))
                .font(type_::CAPTION)
                .color(p.fg)
                .wrap(),
        );
        if !l.names.is_empty() {
            c = c.child(
                text(l.names.join(", "))
                    .key(format!("organize-left-{i}-names"))
                    .font(type_::CAPTION)
                    .color(p.text_secondary)
                    .truncate(),
            );
        }
    }
    if left.len() > LEFT_SHOWN {
        c = c.child(
            text(tn("settings.organizeLeftMore", left.len() - LEFT_SHOWN))
                .key("organize-left-more")
                .font(type_::CAPTION)
                .color(p.text_secondary),
        );
    }
    Some(c)
}

/// The Done screen's list of files that failed (`None` when none): the first few
/// as "name: error" (selected and truncated by `organize_job::failed_preview`),
/// then "and N more".
fn organize_failed_list(failed: &organize_job::FailedPreview, p: &Palette) -> Option<El> {
    if failed.rows.is_empty() {
        return None;
    }
    let mut c = col().key("organize-failed").w_full().gap(space::XXS).child(
        text(t!("settings.organizeFailedTitle").to_string())
            .key("organize-failed-title")
            .font(type_::CAPTION)
            .color(p.text_secondary),
    );
    for (i, (name, error)) in failed.rows.iter().enumerate() {
        c = c.child(
            text(t!("settings.organizeFailedRow", name => name, error => error).to_string())
                .key(format!("organize-failed-{i}"))
                .font(type_::CAPTION)
                .color(p.fg)
                .truncate(),
        );
    }
    if failed.more > 0 {
        c = c.child(
            text(tn("settings.organizeLeftMore", failed.more))
                .key("organize-failed-more")
                .font(type_::CAPTION)
                .color(p.text_secondary),
        );
    }
    Some(c)
}

/// The per-phase card content (without the scrim / modal wrapper).
fn organize_content(phase: &OrganizePhase, p: &Palette) -> El {
    match phase {
        OrganizePhase::Planning => organize_card(p).child(
            text(t!("settings.scanning").to_string())
                .key("organize-planning")
                .font(type_::HEADING)
                .color(p.fg)
                .wrap(),
        ),
        OrganizePhase::Confirm { plan, summary } => {
            let actions = t!(
                "settings.organizeConfirmSummary",
                copy => summary.copy,
                moved => summary.moved,
                dup => tn("settings.organizeDuplicates", summary.dup),
                conflict => tn("settings.organizeConflicts", summary.conflict)
            )
            .to_string();
            let files = t!(
                "settings.organizeConfirmFiles",
                audio => tn("settings.organizeAudioFiles", summary.audio),
                side => tn("settings.organizeSideFiles", summary.side)
            )
            .to_string();
            let mut card = organize_card(p)
                .child(organize_title(
                    t!("settings.organizeConfirmTitle").to_string(),
                    p,
                ))
                .child(
                    col()
                        .key("organize-confirm")
                        .w_full()
                        .gap(space::XXS)
                        .child(
                            text(files)
                                .key("organize-confirm-files")
                                .font(type_::BODY)
                                .color(p.fg)
                                .wrap(),
                        )
                        .child(
                            text(actions)
                                .key("organize-confirm-actions")
                                .font(type_::BODY)
                                .color(p.fg)
                                .wrap(),
                        )
                        .child(
                            text(plan.dest_root.to_string_lossy().into_owned())
                                .font(type_::CAPTION)
                                .color(p.text_secondary)
                                .truncate(),
                        ),
                );
            if summary.folder_inferred > 0 {
                let n = summary.folder_inferred;
                let warning = if summary.disc_folders_available {
                    tn("settings.organizeDiscWarning", n)
                } else {
                    tn("settings.organizeDiscWarningFlat", n)
                };
                card = card.child(
                    text(warning)
                        .key("organize-disc-warning")
                        .font(type_::CAPTION)
                        .color(p.warning)
                        .wrap(),
                );
            }
            if summary.cues_not_rewritten > 0 {
                card = card.child(
                    text(tn(
                        "settings.organizeCuesUnchanged",
                        summary.cues_not_rewritten,
                    ))
                    .key("organize-cues-unchanged")
                    .font(type_::CAPTION)
                    .color(p.text_secondary)
                    .wrap(),
                );
            }
            if let Some(list) = organize_left_list(&summary.left, p) {
                card = card.child(list);
            }
            card.child(
                row()
                    .gap(space::SM)
                    .flex_wrap()
                    .child(organize_button(
                        "organize-cancel",
                        t!("settings.cancel").to_string(),
                        false,
                        p,
                        organize_dismiss,
                    ))
                    .child(organize_button(
                        "organize-confirm-go",
                        t!("settings.confirm").to_string(),
                        true,
                        p,
                        organize_confirm,
                    )),
            )
        }
        OrganizePhase::Applying {
            done,
            total,
            current,
        } => organize_card(p)
            .child(organize_title(
                t!("settings.organizeApplying").to_string(),
                p,
            ))
            .child(
                text(format!("{done} / {total}"))
                    .key("organize-progress")
                    .font(type_::BODY)
                    .color(p.fg),
            )
            .child(
                text(current.clone())
                    .font(type_::CAPTION)
                    .color(p.text_secondary)
                    .truncate(),
            ),
        OrganizePhase::Done { summary, failed } => {
            let line = t!(
                "settings.organizeDoneSummary",
                copied => tn("settings.organizeDoneCopied", summary.copied),
                moved => tn("settings.organizeDoneMoved", summary.moved),
                skipped => tn("settings.organizeDoneSkipped", summary.skipped),
                failed => tn("settings.organizeDoneFailed", summary.failed.len())
            )
            .to_string();
            let mut card = organize_card(p)
                .child(organize_title(
                    t!("settings.organizeDoneTitle").to_string(),
                    p,
                ))
                .child(
                    text(line)
                        .key("organize-done")
                        .font(type_::BODY)
                        .color(p.fg)
                        .wrap(),
                );
            if summary.pruned_dirs > 0 {
                card = card.child(
                    text(tn("settings.organizePruned", summary.pruned_dirs))
                        .key("organize-pruned")
                        .font(type_::CAPTION)
                        .color(p.text_secondary)
                        .wrap(),
                );
            }
            if let Some(list) = organize_failed_list(failed, p) {
                card = card.child(list);
            }
            card.child(row().child(organize_button(
                "organize-close",
                t!("settings.close").to_string(),
                true,
                p,
                organize_dismiss,
            )))
        }
    }
}

/// The managed-library organize **modal**: a centered card over a dim scrim,
/// mounted on the root overlay layer (via [`settings_overlays`]) so it shows over
/// any route. `None` when the flow is idle (`State::organize` is `None`).
///
/// The scrim is a full-window element (`absolute` + `w_full`/`h_full`) that dims
/// the pane; the card inside is the `modal`, so rune traps focus in it, makes the
/// background inert, and dismisses on Escape or an outside (scrim) press in every
/// phase, including mid-Confirm, where an outside press simply cancels (the same
/// as the Cancel button).
pub fn organize_overlay(s: &State, p: &Palette) -> Option<El> {
    let phase = s.organize.as_ref()?;
    Some(dialog::scrim(
        "organize",
        organize_content(phase, p),
        organize_dismiss,
    ))
}

/// Settings' root-mounted overlay layer: the open dropdown's floating panel, if
/// any. [`crate::view`] mounts this after the shell so it draws above everything
/// and escapes the content scroll viewport's clip (see [`dropdown::panel`]).
/// Empty when no settings dropdown is open.
pub fn settings_overlays(s: &State, p: &Palette, cx: &Cx<State>) -> Vec<El> {
    let mut overlays = Vec::new();
    if dropdown::is_open(s, LANG_PICKER) {
        // Match the panel width to the trigger (once it has a committed layout).
        let width = cx.layout_size(LANG_PICKER).map(|wh| wh[0]);
        overlays.push(dropdown::panel(
            LANG_PICKER,
            &language_options(),
            &s.locale_pref,
            width,
            |s: &mut State, id: &str| set_locale_pref(s, id),
            None,
            p,
        ));
    }
    if dropdown::is_open(s, ADD_SOURCE_MENU) {
        overlays.push(add_source_menu(s, p));
    }
    // The remote connect form outlives the add-source menu (opening it closes
    // the menu), so it's gated on its own flag rather than `dropdown::is_open`.
    if let Some(form) = remote_form_overlay(s, p) {
        overlays.push(form);
    }
    if let Some(editor) = theme_editor_overlay(s, p, cx) {
        overlays.push(editor);
    }
    if dropdown::is_open(s, ADD_DSP_MENU) {
        overlays.push(add_dsp_menu(p));
    }
    // A right-clicked EQ band's shape dropdown (keyed `eq-band-type-{unit}-{band}`).
    if let Some(panel) = eq_band_kind_panel(s, p) {
        overlays.push(panel);
    }
    if dropdown::is_open(s, PROFILE_PICKER) {
        // Match the panel width to the trigger; the active profile is pre-selected.
        let width = cx.layout_size(PROFILE_PICKER).map(|wh| wh[0]);
        let active = s.profile_set.active_index().to_string();
        overlays.push(dropdown::panel(
            PROFILE_PICKER,
            &profile_options(s),
            &active,
            width,
            |s: &mut State, id: &str| {
                if let Ok(i) = id.parse::<usize>() {
                    switch_profile(s, i);
                }
            },
            None,
            p,
        ));
    }
    if dropdown::is_open(s, MANAGED_TEMPLATE) {
        // Match the panel width to the trigger (once it has a committed layout).
        let width = cx.layout_size(MANAGED_TEMPLATE).map(|wh| wh[0]);
        overlays.push(dropdown::panel(
            MANAGED_TEMPLATE,
            &preset_options(),
            split_template_id(&s.managed_template).0,
            width,
            |s: &mut State, id: &str| set_managed_layout(s, id),
            None,
            p,
        ));
    }
    if dropdown::is_open(s, MANAGED_MULTI_DISC) {
        let width = cx.layout_size(MANAGED_MULTI_DISC).map(|wh| wh[0]);
        let selected = if split_template_id(&s.managed_template).1 {
            "disc-folders"
        } else {
            "one-folder"
        };
        overlays.push(dropdown::panel(
            MANAGED_MULTI_DISC,
            &multi_disc_options(),
            selected,
            width,
            |s: &mut State, id: &str| set_managed_disc_folders(s, id == "disc-folders"),
            None,
            p,
        ));
    }
    if dropdown::is_open(s, history::HISTORY_RETENTION) {
        // Match the panel width to the trigger (once it has a committed layout).
        let width = cx.layout_size(history::HISTORY_RETENTION).map(|wh| wh[0]);
        let selected = crate::config::load_history_retention();
        overlays.push(dropdown::panel(
            history::HISTORY_RETENTION,
            &history::retention_options(),
            &selected,
            width,
            |s: &mut State, id: &str| crate::set_history_retention(s, id),
            None,
            p,
        ));
    }
    // The Missing files review sub-view draws over the Sources page (below the
    // organize modal, which can still open from anywhere).
    if let Some(modal) = missing_files_overlay(s, p) {
        overlays.push(modal);
    }
    // The Listening History "Clear history" confirm, same tier as the Missing
    // files review above.
    if let Some(modal) = history::clear_confirm_overlay(s, p) {
        overlays.push(modal);
    }
    // The managed-library organize modal draws over everything (and any route),
    // last, so it stacks above any dropdown panel still mounted beneath it.
    if let Some(modal) = organize_overlay(s, p) {
        overlays.push(modal);
    }
    overlays
}

// ── Missing files (card + review sub-view) ───────────────────────────────────
//
// Render-only: every decision (grouping, sorting, selection, the confirm wording,
// the relink-failure message) lives in `crate::missing::MissingFilesModel`, built
// from `host.ghosts()` in `apply_watch`. This renders `s.missing` and dispatches
// the Locate / Forget actions to `crate::relink_missing` / the forget handlers.

/// The Missing files card under Sources: a heading, the current missing count,
/// and a "Review" button that opens the sub-view. The caller renders it only when
/// something is missing, so it never shows a "0 missing" card.
pub fn missing_files_card(s: &State, p: &Palette) -> El {
    card("missing-files", p)
        .child(
            row()
                .w_full()
                .gap(space::MD)
                .items_start()
                .flex_wrap()
                .child(
                    heading(
                        t!("settings.missingFiles.card").to_string(),
                        t!("settings.missingFiles.cardDesc").to_string(),
                        p,
                    )
                    .grow(1.0)
                    .min_w(180.0),
                )
                .child(
                    el().key("missing-files-review")
                        .role("button")
                        .label(t!("settings.missingFiles.review").to_string())
                        .focusable(true)
                        .center_y()
                        .px(space::MD)
                        .py(space::SM)
                        .radius(radius::SM)
                        .fill(p.primary)
                        .cursor(Cursor::Pointer)
                        .child(text(t!("settings.missingFiles.review").to_string()).color(p.bg))
                        .on_press(open_missing_review),
                ),
        )
        .child(
            text(tn("settings.missingFiles.count", s.missing.total()))
                .key("missing-files-count")
                .font(type_::BODY)
                .color(p.text_secondary)
                .wrap(),
        )
}

/// The Missing files review sub-view, a centered modal over the Sources page.
/// `None` when it is not open.
pub fn missing_files_overlay(s: &State, p: &Palette) -> Option<El> {
    if !s.settings_missing_open {
        return None;
    }
    Some(
        col()
            .key("missing-files-modal")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .center()
            .fill(Color::BLACK.alpha(0.45))
            .child(missing_files_panel(s, p).modal(true, close_missing_review)),
    )
}

/// The modal card shell (border, padding, width bounds), mirroring the organize
/// modal so the two dialogs read alike.
fn missing_panel_card(p: &Palette) -> El {
    col()
        .key("missing-files-card")
        .fill(p.card)
        .radius(radius::LG)
        .border_sides([1.0; 4], p.border)
        .padding(space::LG)
        .gap(space::MD)
        .min_w(ORGANIZE_CARD_MIN_W)
        .max_w(ORGANIZE_CARD_MAX_W)
}

/// The modal's content: a header, then either the pending "Forget…" confirmation,
/// the empty state, or the grouped list (with an error line + selection action).
fn missing_files_panel(s: &State, p: &Palette) -> El {
    let mut c = missing_panel_card(p).child(missing_panel_header(p));
    // A pending confirmation takes over the body (the same move as the organizer).
    if let Some(msg) = s.missing.confirm_message() {
        return c.child(missing_confirm_block(msg, p));
    }
    if s.missing.is_empty() {
        return c.child(
            text(t!("settings.missingFiles.empty").to_string())
                .key("missing-files-empty")
                .font(type_::BODY)
                .color(p.text_secondary)
                .wrap(),
        );
    }
    let mut list = col().key("missing-files-list").w_full().gap(space::MD);
    for (i, g) in s.missing.groups().iter().enumerate() {
        list = list.child(missing_group(s, i, g, p));
    }
    c = c.child(list);
    if let Some(err) = &s.missing_error {
        c = c.child(
            text(err.clone())
                .key("missing-files-error")
                .font(type_::CAPTION)
                .color(p.danger)
                .wrap(),
        );
    }
    if s.missing.selected_count() > 0 {
        c = c.child(
            row()
                .key("missing-selection-bar")
                .w_full()
                .gap(space::SM)
                .child(organize_button(
                    "missing-forget-selected",
                    t!("settings.missingFiles.forgetSelected").to_string(),
                    true,
                    p,
                    ask_forget_missing_selected,
                )),
        );
    }
    c
}

/// The modal header: the title + description on the left, a close button right.
fn missing_panel_header(p: &Palette) -> El {
    row()
        .w_full()
        .gap(space::MD)
        .items_start()
        .child(
            col()
                .grow(1.0)
                .gap(space::XXS)
                .child(organize_title(
                    t!("settings.missingFiles.card").to_string(),
                    p,
                ))
                .child(
                    text(t!("settings.missingFiles.cardDesc").to_string())
                        .font(type_::CAPTION)
                        .color(p.text_secondary)
                        .wrap(),
                ),
        )
        .child(
            el().key("missing-files-close")
                .role("button")
                .label(t!("common.back").to_string())
                .focusable(true)
                .px(space::SM)
                .py(space::XS)
                .radius(radius::SM)
                .fill(p.muted)
                .cursor(Cursor::Pointer)
                .child(
                    text(t!("common.back").to_string())
                        .font(type_::LABEL)
                        .color(p.fg),
                )
                .on_press(close_missing_review),
        )
}

/// The "Forget…" confirmation body: the counted warning + Cancel / Forget.
fn missing_confirm_block(msg: String, p: &Palette) -> El {
    col()
        .key("missing-forget-confirm")
        .w_full()
        .gap(space::MD)
        .child(text(msg).font(type_::BODY).color(p.fg).wrap())
        .child(
            row()
                .gap(space::SM)
                .flex_wrap()
                .child(organize_button(
                    "missing-forget-cancel",
                    t!("common.cancel").to_string(),
                    false,
                    p,
                    cancel_forget_missing,
                ))
                .child(organize_button(
                    "missing-forget-go",
                    t!("settings.missingFiles.forgetConfirmAction").to_string(),
                    true,
                    p,
                    confirm_forget_missing,
                )),
        )
}

/// One album group: a select-all box + album/artist/count/"missing since", a
/// per-group "Forget…", then its track rows.
fn missing_group(s: &State, i: usize, g: &MissingGroup, p: &Palette) -> El {
    let album = if g.album.is_empty() {
        basename(&g.last_folder)
    } else {
        g.album.clone()
    };
    let mut c = col()
        .key(format!("missing-group-{i}"))
        .w_full()
        .gap(space::SM)
        .child(
            row()
                .w_full()
                .gap(space::SM)
                .items_center()
                .flex_wrap()
                .child(missing_check(
                    format!("missing-group-check-{i}"),
                    s.missing.group_all_selected(i),
                    // The box toggles selection; its label says so (not "Forget"),
                    // so a screen reader does not announce a delete action.
                    t!("settings.missingFiles.selectAllIn", album => album).to_string(),
                    p,
                    move |s: &mut State| toggle_missing_group(s, i),
                ))
                .child(
                    col()
                        .grow(1.0)
                        .min_w(160.0)
                        .gap(space::XXS)
                        // arch-allow: a missing-files group, its tracks are gone (no album page to open)
                        .child(text(album).font(type_::ITEM_STRONG).color(p.fg).wrap())
                        .child(
                            text(missing_group_subtitle(g))
                                .font(type_::CAPTION)
                                .color(p.text_secondary)
                                .wrap(),
                        ),
                )
                .child(
                    el().key(format!("missing-forget-{i}"))
                        .role("button")
                        .label(t!("settings.missingFiles.forget").to_string())
                        .focusable(true)
                        .px(space::SM)
                        .py(space::XS)
                        .radius(radius::SM)
                        .fill(p.muted)
                        .cursor(Cursor::Pointer)
                        .child(
                            text(t!("settings.missingFiles.forget").to_string())
                                .font(type_::LABEL)
                                .color(p.fg),
                        )
                        .on_press(move |s: &mut State| ask_forget_missing_group(s, i)),
                ),
        );
    for (j, track) in g.tracks.iter().enumerate() {
        c = c.child(missing_file_row(s, i, j, g, track, p));
    }
    c
}

/// "Artist · N tracks · Missing <when>" for a group (artist dropped when blank).
fn missing_group_subtitle(g: &MissingGroup) -> String {
    let tracks = tn("settings.missingFiles.groupTracks", g.tracks.len());
    let since = t!(
        "settings.missingFiles.missingSince",
        when => relative_time(now_unix(), Some(u64::from(g.missing_since_s)))
    )
    .to_string();
    if g.artist.is_empty() {
        format!("{tracks} · {since}")
    } else {
        format!("{} · {tracks} · {since}", g.artist)
    }
}

/// One missing track row: a select box, its title + last path, and a "Locate…"
/// button opening a native file dialog to relink it.
fn missing_file_row(
    s: &State,
    i: usize,
    j: usize,
    g: &MissingGroup,
    track: &MissingTrack,
    p: &Palette,
) -> El {
    let key = track.key();
    let title = if track.title.is_empty() {
        basename(&track.last_path)
    } else {
        track.title.clone()
    };
    let select_key = key.clone();
    row()
        .key(format!("missing-row-{i}-{j}"))
        .w_full()
        .gap(space::SM)
        .items_center()
        .flex_wrap()
        .child(missing_check(
            format!("missing-check-{i}-{j}"),
            s.missing.is_selected(&key),
            title.clone(),
            p,
            move |s: &mut State| toggle_missing(s, select_key.clone()),
        ))
        .child(
            col()
                .grow(1.0)
                .min_w(160.0)
                .gap(space::XXS)
                .child(text(title).font(type_::BODY).color(p.fg).truncate())
                .child(
                    text(track.last_path.to_string_lossy().into_owned())
                        .font(type_::CAPTION)
                        .color(p.text_secondary)
                        .truncate(),
                ),
        )
        .child(missing_locate_button(i, j, g.root.clone(), track, p))
}

/// The per-row "Locate…" button: opens a native file dialog filtered to audio,
/// starting in the track's last folder (or the nearest ancestor that still
/// exists), and relinks the ghost to the chosen file.
fn missing_locate_button(
    i: usize,
    j: usize,
    root: std::path::PathBuf,
    track: &MissingTrack,
    p: &Palette,
) -> El {
    let uid = track.uid;
    let title = if track.title.is_empty() {
        basename(&track.last_path)
    } else {
        track.title.clone()
    };
    let start_dir = nearest_existing_dir(&track.last_path);
    el().key(format!("missing-locate-{i}-{j}"))
        .role("button")
        .label(t!("settings.missingFiles.locate").to_string())
        .focusable(true)
        .px(space::SM)
        .py(space::XS)
        .radius(radius::SM)
        .fill(p.primary)
        .cursor(Cursor::Pointer)
        .child(
            text(t!("settings.missingFiles.locate").to_string())
                .font(type_::LABEL)
                .color(p.bg),
        )
        .on_press_tx(move |_s: &mut State, tx: &mut Tx| {
            let relink_root = root.clone();
            tx.open_file(
                FileDialogOptions {
                    title: t!("settings.missingFiles.locateDialog", title => title.clone())
                        .to_string(),
                    directory: start_dir.clone(),
                    ..Default::default()
                }
                .filter("Audio", crate::open_files::AUDIO_EXTS),
                move |s: &mut State, result, _tx| {
                    if let Ok(Some(path)) = result {
                        relink_missing(s, relink_root.clone(), uid, path);
                    }
                },
            );
        })
}

/// A small square check box (shared by the group select-all and per-row ticks).
fn missing_check(
    key: String,
    checked: bool,
    label: String,
    p: &Palette,
    on_press: impl Fn(&mut State) + 'static,
) -> El {
    let mut t = el()
        .key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .size(TOGGLE_PX, TOGGLE_PX)
        .radius(radius::XS)
        .center()
        .cursor(Cursor::Pointer)
        .fill(if checked { p.primary } else { p.muted })
        .on_press(on_press);
    if checked {
        t = t.child(icon(&icons::CHECK, TOGGLE_ICON_PX).color(p.bg));
    }
    t
}

/// The nearest ancestor of `path` that still exists on disk, so a "Locate…"
/// dialog opens somewhere real even after the whole folder was removed. `None`
/// when no ancestor exists (or the path is bare).
fn nearest_existing_dir(path: &Path) -> Option<std::path::PathBuf> {
    let mut cur = path.parent();
    while let Some(dir) = cur {
        if dir.is_dir() {
            return Some(dir.to_path_buf());
        }
        cur = dir.parent();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{ExclusiveDisplay, exclusive_display};
    use soul_player_host::{ExclusiveStatus, SignalPath, SourceCodec, SourceFormat};

    fn sp(exclusive: bool) -> SignalPath {
        SignalPath {
            source: SourceFormat::Pcm { bits: 24 },
            codec: SourceCodec::Flac,
            decoded_rate: 96_000,
            decoded_bits: 24,
            channels: 2,
            replay_gain_db: 0.0,
            device_rate: 96_000,
            resampling: false,
            output_bits: 24,
            exclusive,
            loudness: None,
        }
    }

    /// Release notes collapse past the cap with a Show more/less toggle, and show in full
    /// (no toggle) when they fit. Pure, so the cap/toggle rule is tested without a Runtime.
    #[test]
    fn release_notes_view_collapses_past_the_cap_and_expands() {
        use super::release_notes_view;
        let long: Vec<(bool, String)> = (0..9).map(|i| (false, format!("line {i}"))).collect();
        // Collapsed: the first `cap` lines, and a toggle is offered.
        let (shown, toggle) = release_notes_view(&long, false, 6);
        assert_eq!(shown.len(), 6, "collapsed shows the first cap lines");
        assert!(toggle, "more than the cap offers a toggle");
        // Expanded: every line, the toggle stays (now it reads Show less).
        let (shown, toggle) = release_notes_view(&long, true, 6);
        assert_eq!(shown.len(), 9, "expanded shows them all");
        assert!(toggle);
        // At or below the cap: everything shows, no toggle, in either state.
        let short: Vec<(bool, String)> = (0..6).map(|i| (false, format!("line {i}"))).collect();
        assert_eq!(release_notes_view(&short, false, 6), (&short[..], false));
        assert_eq!(release_notes_view(&short, true, 6), (&short[..], false));
    }

    /// The ReplayGain-preamp slider's position<->dB map must be a true inverse pair
    /// over the ±GAIN_LIMIT_DB range (endpoints, unity midpoint, clamp, round-trip),
    /// so dragging the slider and reading the number back never drift. Both fns were
    /// untested.
    #[test]
    fn preamp_slider_and_db_are_inverse_maps_over_the_gain_range() {
        use super::{GAIN_LIMIT_DB, db_to_slider, slider_to_db};

        // slider_to_db: 0.0 -> -limit, 0.5 -> 0 dB (unity), 1.0 -> +limit (within the
        // 0.1 dB rounding quantum).
        assert!(
            (slider_to_db(0.0) - (-GAIN_LIMIT_DB)).abs() < 0.06,
            "slider 0.0 maps to -GAIN_LIMIT_DB"
        );
        assert!(
            slider_to_db(0.5).abs() < 0.06,
            "slider 0.5 maps to 0 dB (unity)"
        );
        assert!(
            (slider_to_db(1.0) - GAIN_LIMIT_DB).abs() < 0.06,
            "slider 1.0 maps to +GAIN_LIMIT_DB"
        );

        // db_to_slider: the exact affine inverse (no rounding) at the endpoints + unity.
        assert!((db_to_slider(-GAIN_LIMIT_DB) - 0.0).abs() < 1e-6);
        assert!((db_to_slider(0.0) - 0.5).abs() < 1e-6);
        assert!((db_to_slider(GAIN_LIMIT_DB) - 1.0).abs() < 1e-6);

        // Out-of-range dB clamps onto [0, 1], a slider can't leave its track.
        assert_eq!(db_to_slider(GAIN_LIMIT_DB + 100.0), 1.0);
        assert_eq!(db_to_slider(-GAIN_LIMIT_DB - 100.0), 0.0);

        // Round-trip: a grid-aligned dB inside the range survives db -> slider -> db
        // within the 0.1 dB quantum (slider_to_db rounds to 0.1).
        for &db in &[-12.0_f32, -6.0, -0.5, 0.0, 3.0, 6.0, 12.0] {
            if db.abs() <= GAIN_LIMIT_DB {
                let back = slider_to_db(db_to_slider(db));
                assert!((back - db).abs() < 0.05, "dB {db} round-trips to {back}");
            }
        }
    }

    /// Remote-URL equality normalization (persisted-vs-live comparison): trailing
    /// slashes are trimmed so `http://h:8080/` and `http://h:8080` compare equal,
    /// mirroring the host's own `trim_end_matches('/')`. Previously untested.
    #[test]
    fn normalize_remote_url_trims_trailing_slashes_for_equality() {
        use super::normalize_remote_url;

        assert_eq!(normalize_remote_url("http://h:8080/"), "http://h:8080");
        assert_eq!(
            normalize_remote_url("http://h:8080"),
            "http://h:8080",
            "a URL with no trailing slash is unchanged"
        );
        // The one variance a persisted and a live URL can differ by normalizes away.
        assert_eq!(
            normalize_remote_url("http://h:8080/"),
            normalize_remote_url("http://h:8080"),
        );
        // `trim_end_matches` trims ALL trailing slashes (the host mirrors this), but
        // never an interior slash or a path segment's content.
        assert_eq!(normalize_remote_url("http://h:8080//"), "http://h:8080");
        assert_eq!(
            normalize_remote_url("http://h:8080/v0/"),
            "http://h:8080/v0"
        );
    }

    #[test]
    fn exclusive_display_maps_status_to_the_right_message() {
        use ExclusiveDisplay::*;
        // Not requested → shared by choice (the status is irrelevant).
        assert_eq!(
            exclusive_display(true, false, None, ExclusiveStatus::Shared),
            Shared
        );
        // Active: the live signal path says exclusive → show the backend + device format.
        // The API name is platform-specific (CI runs on Linux/macOS too), so assert via
        // the same helper instead of hardcoding "WASAPI".
        assert_eq!(
            exclusive_display(true, true, Some(sp(true)), ExclusiveStatus::Active),
            Active(format!(
                "{} exclusive · 96 kHz · 24-bit",
                crate::views::signal_path::output_api()
            ))
        );
        // Requested, fell back to shared → surface the DEVICE'S reason verbatim.
        assert_eq!(
            exclusive_display(
                true,
                true,
                Some(sp(false)),
                ExclusiveStatus::FellBack("device is in use by another app".into()),
            ),
            FellBack("device is in use by another app".into())
        );
        // Requested + strict, couldn't open → stopped, with the reason.
        assert_eq!(
            exclusive_display(
                true,
                true,
                None,
                ExclusiveStatus::Unavailable("no exclusive format".into()),
            ),
            Stopped("no exclusive format".into())
        );
        // Requested, but no device has spawned yet → pending (applies next session).
        assert_eq!(
            exclusive_display(true, true, None, ExclusiveStatus::Shared),
            Pending
        );

        // No exclusive backend in this build: the answer is the same whatever
        // the toggle, the signal path or the last spawn said, the user must be
        // told the feature isn't there, not shown a stale "fell back" reason or
        // a hopeful "pending" for something that will never apply.
        for (requested, path, status) in [
            (false, None, ExclusiveStatus::Shared),
            (true, None, ExclusiveStatus::Shared),
            (true, Some(sp(true)), ExclusiveStatus::Active),
            (
                true,
                Some(sp(false)),
                ExclusiveStatus::FellBack("not available on this platform".into()),
            ),
            (
                true,
                None,
                ExclusiveStatus::Unavailable("not available on this platform".into()),
            ),
        ] {
            assert_eq!(
                exclusive_display(false, requested, path, status),
                Unsupported,
                "an unsupported build always reports Unsupported (requested={requested})"
            );
        }
    }

    /// The status badge must make "applied right now" visually distinct from "idle"
    /// and "not applied yet", the whole point of the card. Active is its own kind
    /// (prominent); shared is neutral; everything that isn't actually bit-perfect
    /// (pending / fell back / stopped) reads as attention and surfaces its detail.
    #[test]
    fn exclusive_status_badge_distinguishes_applied_from_idle() {
        use super::{StatusKind, exclusive_status};
        use ExclusiveDisplay::*;

        let (txt, kind) = exclusive_status(&Active("96 kHz · 24-bit".to_string()));
        assert_eq!(
            kind,
            StatusKind::Active,
            "live bit-perfect is the Active kind"
        );
        assert!(
            txt.contains("96 kHz · 24-bit"),
            "names the live format: {txt}"
        );

        assert_eq!(
            exclusive_status(&Shared).1,
            StatusKind::Neutral,
            "shared/off is neutral, not a working state"
        );
        assert_eq!(
            exclusive_status(&Pending).1,
            StatusKind::Attention,
            "pending is NOT applied yet → attention, never Active"
        );

        let (fb, fk) = exclusive_status(&FellBack("device in use".to_string()));
        assert_eq!(fk, StatusKind::Attention);
        assert!(
            fb.contains("device in use"),
            "surfaces the fallback reason: {fb}"
        );
        assert_eq!(
            exclusive_status(&Stopped("no format".to_string())).1,
            StatusKind::Attention
        );

        // The three kinds are genuinely distinct, so applied never looks like idle.
        assert_ne!(StatusKind::Active, StatusKind::Neutral);
        assert_ne!(StatusKind::Active, StatusKind::Attention);
    }

    /// A package-managed install must not be told "updates are turned off for
    /// this build". They are not off, they arrive through apt, dnf or flatpak,
    /// and the app deliberately does not touch a root-owned binary. The two
    /// cases look identical to `supported == false`, so the message is the only
    /// thing distinguishing them, and getting it wrong turns working behaviour
    /// into a bug report.
    #[test]
    fn the_updates_page_distinguishes_package_managed_from_disabled() {
        use crate::State;
        let _locale = crate::config::use_test_locale("en");
        let mut s = State::new(soul_player_host::PlayerHandle::offline());

        s.update.supported = false;
        s.update.managed_elsewhere = true;
        let managed = super::update_status_text(&s);
        assert!(
            managed.to_lowercase().contains("package manager"),
            "a .deb/.rpm/Flatpak install should be pointed at its package \
             manager, got {managed:?}"
        );

        s.update.managed_elsewhere = false;
        let off = super::update_status_text(&s);
        assert_ne!(
            off, managed,
            "a build with updates compiled out is a different situation and \
             must not reuse the package-manager wording"
        );
        assert!(off.to_lowercase().contains("build"), "got {off:?}");
    }

    /// The skip notice has to answer "how many, which formats, and why", a bare
    /// count is the thing users already complain about, because it does not say
    /// whether the files are unplayable everywhere or just in this build.
    #[test]
    fn skip_notice_names_every_format_and_its_reason() {
        use std::path::Path;

        use super::skip_notice_text;
        use soul_player_host::{SkipReason, SkippedGroup};
        let _locale = crate::config::use_test_locale("en");

        let groups = vec![
            SkippedGroup {
                extension: "aac".into(),
                reason: SkipReason::DecoderDisabled,
                count: 2,
            },
            SkippedGroup {
                extension: "wma".into(),
                reason: SkipReason::UnsupportedFormat,
                count: 1,
            },
        ];
        let text = skip_notice_text(Path::new("/music/Rips"), &groups);
        // The total is the SUM across groups, not the number of groups, the two
        // differ exactly when it matters (here: 3 files, 2 formats).
        assert!(
            text.starts_with("3 files skipped in Rips: "),
            "expected a total and the folder name, got {text:?}"
        );
        assert!(
            text.contains("2 .aac (decoder not enabled in this build)"),
            "the gated-decoder reason must be stated, these files WOULD play in \
             another build, and the user can act on that; got {text:?}"
        );
        assert!(
            text.contains("1 .wma (format not supported)"),
            "an unsupported format must be named too; got {text:?}"
        );
    }

    /// The folder shown is the source's own name, not its whole path, the card
    /// is already narrow and the full path pushes the reason off the end.
    #[test]
    fn skip_notice_shows_the_folder_name_not_the_whole_path() {
        use std::path::Path;

        use super::skip_notice_text;
        use soul_player_host::{SkipReason, SkippedGroup};
        let _locale = crate::config::use_test_locale("en");

        let groups = vec![SkippedGroup {
            extension: "ape".into(),
            reason: SkipReason::UnsupportedFormat,
            count: 7,
        }];
        let text = skip_notice_text(Path::new("/home/me/Music/Lossless Archive"), &groups);
        assert!(text.contains("Lossless Archive"), "got {text:?}");
        assert!(
            !text.contains("/home/me"),
            "the leading path must not be shown; got {text:?}"
        );
        assert!(text.contains("7 .ape"), "got {text:?}");
    }

    /// The output picker says up front which devices can never be bit-perfect.
    #[test]
    fn output_picker_captions_each_device_with_its_transport() {
        use super::{Transport, output_card, transport_caption};
        use crate::State;
        use rune::{Cx, El, Env, Runtime};
        let _locale = crate::config::use_test_locale("en");

        assert_eq!(transport_caption(&Transport::Usb), "USB");
        assert_eq!(transport_caption(&Transport::BuiltIn), "Built-in");
        assert_eq!(
            transport_caption(&Transport::AirPlay),
            "AirPlay · not bit-perfect"
        );
        assert_eq!(
            transport_caption(&Transport::Bluetooth),
            "Bluetooth · not bit-perfect"
        );

        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            output_card(s, &p)
        }
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.output_devices = vec!["Speakers".into(), "Living Room".into(), "Unknown".into()];
        s.output_transports = [
            ("Speakers".to_string(), Transport::BuiltIn),
            ("Living Room".to_string(), Transport::AirPlay),
        ]
        .into_iter()
        .collect();
        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (900.0, 720.0), env);
        rt.frame(0.0);
        let texts: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
        assert!(texts.iter().any(|t| t == "Built-in"), "{texts:?}");
        assert!(
            texts.iter().any(|t| t == "AirPlay · not bit-perfect"),
            "{texts:?}"
        );
        assert!(
            texts.iter().any(|t| t == "Unknown"),
            "a device with no known transport still lists"
        );
        let airplay = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("output-1"))
            .expect("the AirPlay button");
        assert_eq!(
            airplay.label.as_deref(),
            Some("Living Room, AirPlay · not bit-perfect"),
            "screen readers hear the warning too"
        );
    }

    /// The picker highlight follows the LIVE active device
    /// (`State.output_device_active`, refreshed from the host every tick), not just
    /// the pinned `State.output_device`: a follow-default auto-switch must show up
    /// here too, not only a manual pick.
    #[test]
    fn output_picker_highlights_the_live_active_device_not_the_pin() {
        use super::output_card;
        use crate::State;
        use rune::{Cx, El, Env, Runtime};
        let _locale = crate::config::use_test_locale("en");

        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            output_card(s, &p)
        }
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.output_devices = vec!["Speakers".into(), "Living Room".into()];
        // The user pinned "Speakers", but a follow-default auto-switch moved
        // playback onto "Living Room": the picker must show the LIVE device,
        // not the stale pin.
        s.output_device = Some("Speakers".to_string());
        s.output_device_active = Some("Living Room".to_string());
        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (900.0, 720.0), env);
        rt.frame(0.0);
        let p = crate::theme::night();
        let elements = rt.elements();
        let speakers = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("output-0"))
            .expect("the Speakers button");
        let living_room = elements
            .iter()
            .find(|e| e.key.as_deref() == Some("output-1"))
            .expect("the Living Room button");
        assert_eq!(
            living_room.fill, p.primary,
            "the live active device is highlighted, even though it isn't the pin"
        );
        assert_eq!(
            speakers.fill, p.muted,
            "the pinned-but-not-live device is NOT highlighted"
        );
    }

    /// The "Follow the default output device" toggle renders inside the Output
    /// card, key-addressable like the Exclusive card's toggles, so headless UI
    /// tests (and screen readers) can find it without a live device.
    #[test]
    fn output_card_renders_the_follow_default_toggle() {
        use super::output_card;
        use crate::State;
        use rune::{Cx, El, Env, Runtime};
        let _locale = crate::config::use_test_locale("en");

        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            output_card(s, &p)
        }
        let s = State::new(soul_player_host::PlayerHandle::offline());
        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, test_view, (900.0, 720.0), env);
        rt.frame(0.0);
        let toggle = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("output-follow-default-toggle"))
            .expect("the follow-default toggle is present in the Output card");
        assert_eq!(
            toggle.label.as_deref(),
            Some("Follow the default output device"),
            "the toggle's accessible label should match settings.followDefault"
        );
    }

    /// The Listening-History "Share with servers" sub-toggle is INERT (not focusable, not
    /// pressable) while the master "Record history" toggle is off, so a press cannot silently flip
    /// the hidden stored share preference with no visible change; it becomes interactive once
    /// recording is enabled. Guards the `switch_row` `interactive` gate.
    #[test]
    fn the_history_share_subtoggle_is_inert_until_recording_is_enabled() {
        use super::history::listening_history_card;
        use crate::State;
        use rune::{Cx, El, Env, Runtime};
        let _locale = crate::config::use_test_locale("en");
        let _cfg = crate::config::use_test_config_dir();

        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            listening_history_card(s, &p)
        }
        let share_toggle = |rt: &mut Runtime<State>| {
            rt.frame(0.0);
            rt.elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("history-share-toggle"))
                .expect("the share sub-toggle renders")
        };

        // Recording OFF: the share sub-toggle is gated -> inert (not focusable).
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        crate::set_history_enabled(&mut s, false);
        let mut rt = Runtime::new(
            s,
            test_view,
            (900.0, 720.0),
            Env {
                system_dark: true,
                scale: 2.0,
            },
        );
        assert!(
            !share_toggle(&mut rt).focusable,
            "with recording off, the share sub-toggle is inert (not focusable), so a press can't \
             flip the hidden share preference"
        );

        // Recording ON: the share sub-toggle becomes interactive (focusable).
        let mut s2 = State::new(soul_player_host::PlayerHandle::offline());
        crate::set_history_enabled(&mut s2, true);
        let mut rt2 = Runtime::new(
            s2,
            test_view,
            (900.0, 720.0),
            Env {
                system_dark: true,
                scale: 2.0,
            },
        );
        assert!(
            share_toggle(&mut rt2).focusable,
            "with recording on, the share sub-toggle is interactive (focusable)"
        );
    }

    /// While the first (off-thread, possibly multi-second) device enumeration is still in
    /// flight, the picker shows a "scanning" row rather than a mistaken "none detected"; once
    /// it lands and the list is genuinely empty, it shows the real "none" message instead.
    #[test]
    fn output_picker_shows_a_scanning_row_until_devices_load() {
        use super::output_card;
        use crate::State;
        use rune::{Cx, El, Env, Runtime};
        let _locale = crate::config::use_test_locale("en");

        fn test_view(s: &State, cx: &mut Cx<State>) -> El {
            let p = crate::current_palette(s, cx.system_dark());
            output_card(s, &p)
        }

        // Still enumerating (empty list, loading) → a "scanning" row, NOT "none detected".
        let mut s = State::new(soul_player_host::PlayerHandle::offline());
        s.output_devices.clear();
        s.output_devices_loading = true;
        let mut rt = Runtime::new(
            s,
            test_view,
            (900.0, 720.0),
            Env {
                system_dark: true,
                scale: 2.0,
            },
        );
        rt.frame(0.0);
        let texts: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
        assert!(
            texts.iter().any(|t| t.contains("Scanning")),
            "a scanning row shows while the first enumeration is in flight: {texts:?}"
        );
        assert!(
            !texts.iter().any(|t| t.contains("No output devices")),
            "the 'none detected' message must NOT show while still scanning: {texts:?}"
        );

        // Enumeration landed, still empty → the real "none detected" message, no scanning row.
        let mut s2 = State::new(soul_player_host::PlayerHandle::offline());
        s2.output_devices.clear();
        s2.output_devices_loading = false;
        let mut rt2 = Runtime::new(
            s2,
            test_view,
            (900.0, 720.0),
            Env {
                system_dark: true,
                scale: 2.0,
            },
        );
        rt2.frame(0.0);
        let texts2: Vec<String> = rt2.elements().into_iter().filter_map(|e| e.text).collect();
        assert!(
            texts2.iter().any(|t| t.contains("No output devices")),
            "once loaded and empty, show the real 'none detected' message: {texts2:?}"
        );
        assert!(
            !texts2.iter().any(|t| t.contains("Scanning")),
            "no scanning row once the enumeration has landed: {texts2:?}"
        );
    }
}
