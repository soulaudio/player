//! The "Metadata" settings card (Music Data tab): the Metadata Manager's
//! default write destination for a fresh review session, and whether an
//! Embed/Both write keeps a `.bak` of each original file. Copies `radio.rs`'s
//! card + `switch_row` shape; the destination picker mirrors
//! `views::metadata::dest_control`'s three-way segmented control, kept local
//! (not shared) because each binds to a different target: the review
//! session's live `dest` there, this card's PERSISTED default here.
#![forbid(unsafe_code)]

use rune::{Cursor, El, col, el, row, text};
use soul_player_host::MetaDest;

use super::{card, heading, switch_row};
use crate::State;
use crate::theme::Palette;
use crate::ui::{fx, radius, space, type_};

pub(super) fn metadata_card(s: &State, p: &Palette) -> El {
    card("metadata-settings-card", p)
        .child(heading(
            t!("settings.metadata.title").to_string(),
            t!("settings.metadata.desc").to_string(),
            p,
        ))
        .child(default_dest_section(s, p))
        .child(switch_row(
            "metadata-embed-backup",
            t!("settings.metadata.embedBackup").to_string(),
            t!("settings.metadata.embedBackupDesc").to_string(),
            s.metadata_embed_backup,
            true,
            |s: &mut State| crate::set_metadata_embed_backup(s, !s.metadata_embed_backup),
            p,
        ))
}

/// The default write-destination section: a caption over the segmented
/// Overlay/Embed/Both picker, bound to the PERSISTED default
/// (`State::metadata_default_dest`), not a live review session's own choice.
fn default_dest_section(s: &State, p: &Palette) -> El {
    col()
        .w_full()
        .gap(space::XS)
        .child(
            text(t!("settings.metadata.defaultDest").to_string())
                .font(type_::CAPTION)
                .color(p.text_secondary),
        )
        .child(default_dest_control(p, s.metadata_default_dest))
}

/// The three-way Overlay/Embed/Both segmented control, bound to the persisted
/// default (see [`default_dest_section`]).
fn default_dest_control(p: &Palette, dest: MetaDest) -> El {
    row()
        .key("metadata-default-dest")
        .center_y()
        .gap(2.0)
        .fill(p.muted)
        .radius(radius::SM)
        .padding(2.0)
        .child(default_dest_option(
            "metadata-default-dest-overlay",
            t!("metadata.dest.overlay").to_string(),
            MetaDest::Overlay,
            dest,
            p,
        ))
        .child(default_dest_option(
            "metadata-default-dest-embed",
            t!("metadata.dest.embed").to_string(),
            MetaDest::Embed,
            dest,
            p,
        ))
        .child(default_dest_option(
            "metadata-default-dest-both",
            t!("metadata.dest.both").to_string(),
            MetaDest::Both,
            dest,
            p,
        ))
}

/// One segment of the default-destination picker: filled with the primary
/// colour when it is the current default, a quiet hoverable button otherwise.
/// Pressing it persists that destination as the new default (see
/// [`crate::set_metadata_default_dest`]).
fn default_dest_option(
    key: &str,
    label: String,
    this: MetaDest,
    current: MetaDest,
    p: &Palette,
) -> El {
    let base = el()
        .key(key.to_string())
        .role("button")
        .label(label.clone())
        .focusable(true)
        .px(space::MD)
        .py(space::XS)
        .radius(radius::XS)
        .center()
        .cursor(Cursor::Pointer)
        .on_press(move |s: &mut State| crate::set_metadata_default_dest(s, this));
    if this == current {
        base.fill(p.primary)
            .child(text(label).font(type_::LABEL).color(p.bg))
    } else {
        base.hover(p.fg.alpha(fx::HOVER))
            .press(p.fg.alpha(fx::PRESS))
            .child(text(label).font(type_::LABEL).color(p.fg))
    }
}
