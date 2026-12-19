//! State mutation helpers extracted from main.rs: the EQ/DSP chain edits,
//! the managed-library file-move path logic, loudness metric selection, and the
//! seek-scrub settling. Free functions over `State`, called from the view/update.

use super::*;

/// Persist the DSP chain and push the whole chain to the live stream (the device
/// sink reads it each block and bumps its own `generation`). Shared by every EQ
/// edit, the mutators write `dsp_units` directly, so this writes the live chain
/// back into the active profile (auto-save), then saves + pushes.
pub(crate) fn apply_dsp(s: &mut State) {
    // Write the live chain back into the active profile (auto-save), then persist + push.
    // Only the pushed copy gets each card's auto-headroom folded into its preamp; the
    // saved profile keeps the user's manual preamp (so it round-trips unchanged). The
    // host's always-on true-peak limiter guards whatever the headroom estimate misses.
    s.profile_set
        .set_active_chain(soul_player_host::DspChain::new(s.dsp_units.clone()));
    config::save_profiles(&s.profile_set);
    s.host.set_dsp_chain(chain_with_headroom(&s.dsp_units));
}

/// The transparent per-card auto-headroom estimate ([`eq_headroom_db`]) and the live-chain
/// fold ([`chain_with_headroom`]) live in the shared `soul-audio-dsp` crate, so the desktop
/// and the DAP compute them identically. Re-exported under the app's names for the EQ views
/// and tests. `eq_headroom_db(bands, preamp)` returns the negative pull-down (`<= 0`) that
/// keeps a unit's combined response under 0 dBFS; `chain_with_headroom` folds it into each
/// card that has auto-headroom on, leaving the others (and the stored preamps) untouched.
pub(crate) use soul_player_host::chain_with_headroom;
/// The single-EQ headroom estimate, used only by the EQ tests (the live path folds via
/// [`chain_with_headroom`]); aliased to the app's historical name.
#[cfg(test)]
pub(crate) use soul_player_host::headroom_db as eq_headroom_db;

/// Toggle one EQ card's auto-headroom (its per-card "prevent clipping"); persists and
/// re-pushes the chain so the change takes effect live.
pub(crate) fn set_eq_card_auto_headroom(s: &mut State, idx: usize, on: bool) {
    if let Some(eq) = s.dsp_units.get_mut(idx).and_then(|u| u.as_eq_mut()) {
        eq.auto_headroom = on;
        apply_dsp(s);
    }
}

/// The bands of the EQ unit at `unit` (empty if the index is out of range or the
/// unit isn't an EQ), the graph/editor read through this.
pub(crate) fn unit_bands(s: &State, unit: usize) -> &[Band] {
    match s.dsp_units.get(unit).and_then(DspUnit::as_eq) {
        Some(eq) => &eq.bands,
        None => &[],
    }
}

/// The preamp (dB) of the EQ unit at `unit` (0 if out of range / not an EQ).
pub(crate) fn unit_preamp(s: &State, unit: usize) -> f32 {
    s.dsp_units
        .get(unit)
        .and_then(DspUnit::as_eq)
        .map_or(0.0, |eq| eq.preamp_db)
}

/// Whether the DSP unit at `unit` is enabled (false if the index is out of range).
pub(crate) fn unit_enabled(s: &State, unit: usize) -> bool {
    s.dsp_units.get(unit).is_some_and(DspUnit::enabled)
}

/// A mutable handle to band `band` of the EQ unit at `unit`, if both exist.
pub(crate) fn band_mut(s: &mut State, unit: usize, band: usize) -> Option<&mut Band> {
    s.dsp_units
        .get_mut(unit)
        .and_then(DspUnit::as_eq_mut)
        .and_then(|eq| eq.bands.get_mut(band))
}

/// Clear the transient editor selection + node drag, used when the chain changes
/// shape (add / remove / reorder), so no card points at a stale (unit, band). Also
/// drops any in-flight inline rename, whose unit index would otherwise dangle onto a
/// moved / removed card.
pub(crate) fn clear_eq_editor(s: &mut State) {
    s.eq_selected = None;
    s.eq_drag = None;
    s.dsp_rename = None;
    // Disarm the card too: unit indices shift on add/remove/reorder/profile-switch (the
    // callers of this), so a stale armed index would point at the wrong card.
    s.dsp_active = None;
}

/// Arm DSP unit `i`'s card (clicking into it), so its node / number-box wheel gestures
/// adjust values; clears any armed card first so only one is ever active.
pub(crate) fn arm_dsp_card(s: &mut State, i: usize) {
    s.dsp_active = Some(i);
}

/// Disarm whatever card is armed (clicking outside, or the pencil toggle), so wheel
/// gestures over the EQ fall through to the page scroll again.
pub(crate) fn disarm_dsp_card(s: &mut State) {
    s.dsp_active = None;
}

/// Whether unit `i`'s card is armed, so its node / number-box wheel gestures adjust
/// values instead of scrolling the page.
pub(crate) fn dsp_card_armed(s: &State, i: usize) -> bool {
    s.dsp_active == Some(i)
}

/// Toggle whether unit `i`'s card is expanded (its body shown).
pub(crate) fn toggle_dsp_expanded(s: &mut State, i: usize) {
    if let Some(open) = s.dsp_expanded.get_mut(i) {
        *open = !*open;
    }
}

/// Toggle whether unit `i`'s band table is expanded (within its open card).
pub(crate) fn toggle_eq_bands_expanded(s: &mut State, i: usize) {
    if let Some(open) = s.eq_bands_expanded.get_mut(i) {
        *open = !*open;
    }
}

/// Append a new EQ unit (enabled, default bands) and open its card.
pub(crate) fn add_dsp_unit(s: &mut State) {
    s.dsp_units.push(DspUnit::Eq(EqUnit::default()));
    s.dsp_expanded.push(true);
    s.eq_bands_expanded.push(true);
    clear_eq_editor(s);
    apply_dsp(s);
}

/// Remove EQ unit `i`, dropping its expand flags with it.
pub(crate) fn remove_dsp_unit(s: &mut State, i: usize) {
    if i >= s.dsp_units.len() {
        return;
    }
    s.dsp_units.remove(i);
    if i < s.dsp_expanded.len() {
        s.dsp_expanded.remove(i);
    }
    if i < s.eq_bands_expanded.len() {
        s.eq_bands_expanded.remove(i);
    }
    clear_eq_editor(s);
    apply_dsp(s);
}

/// Enable/disable unit `i` from its own card header (any unit, there is no master
/// toggle, each card owns its enable).
pub(crate) fn set_dsp_unit_enabled(s: &mut State, i: usize, on: bool) {
    if let Some(unit) = s.dsp_units.get_mut(i) {
        unit.set_enabled(on);
    }
    apply_dsp(s);
}

/// Open the inline rename editor for unit `unit`'s title (double-click the title):
/// commits any already-open rename first, seeds the buffer from the unit's current
/// name (empty if unnamed), focuses it, and selects all so the first keystroke
/// replaces it. Mirrors [`eq_edit_start`] for the number editor.
pub(crate) fn start_dsp_rename(s: &mut State, unit: usize) {
    commit_dsp_rename(s);
    let current = s
        .dsp_units
        .get(unit)
        .and_then(DspUnit::name)
        .unwrap_or("")
        .to_string();
    s.dsp_rename_buf = rune::TextEdit::new(current);
    s.dsp_rename_buf.focused = true;
    s.dsp_rename_buf.anchor = 0; // select-all (caret at end, anchor at start) → typing replaces
    s.dsp_rename = Some(unit);
}

/// Commit the open rename: trim the buffer and write it as the unit's name (a blank
/// buffer clears the name, so the unit reverts to showing just its type). No-op when
/// nothing is being renamed. Mirrors [`commit_eq_edit`].
pub(crate) fn commit_dsp_rename(s: &mut State) {
    let Some(unit) = s.dsp_rename.take() else {
        return;
    };
    let name = s.dsp_rename_buf.text.trim().to_string();
    set_dsp_unit_name(s, unit, (!name.is_empty()).then_some(name));
}

/// Set (or clear, with `None`) unit `unit`'s user-given name, then persist + push the
/// chain. The name lives inside `dsp_units[unit]`, so reorder/remove carry it for free.
pub(crate) fn set_dsp_unit_name(s: &mut State, unit: usize, name: Option<String>) {
    if let Some(u) = s.dsp_units.get_mut(unit) {
        u.set_name(name);
    }
    apply_dsp(s);
}

/// Move unit `from` to position `to` (the card drag-reorder), carrying its expand
/// flag along so the card stays open/closed as it moves.
pub(crate) fn reorder_dsp_units(s: &mut State, from: usize, to: usize) {
    let n = s.dsp_units.len();
    if from >= n || to >= n || from == to {
        return;
    }
    let unit = s.dsp_units.remove(from);
    s.dsp_units.insert(to, unit);
    if from < s.dsp_expanded.len() {
        let open = s.dsp_expanded.remove(from);
        s.dsp_expanded.insert(to.min(s.dsp_expanded.len()), open);
    }
    if from < s.eq_bands_expanded.len() {
        let open = s.eq_bands_expanded.remove(from);
        s.eq_bands_expanded
            .insert(to.min(s.eq_bands_expanded.len()), open);
    }
    clear_eq_editor(s);
    apply_dsp(s);
}

// ---- DSP profiles (named snapshots of the DSP chain) ----
//
// The set, its switching and the unique-naming live in `soul_player_host::ProfileSet`
// (the shared `soul-audio-dsp` crate, reused by the DAP). These wrappers delegate to it,
// then refresh the UI + persist + push.

/// Point the live UI at the active profile: load its chain into `dsp_units`, reset the
/// expand flags (first card open), and clear the EQ editor. Shared by every profile
/// switch / create / delete.
pub(crate) fn load_active_profile_into_ui(s: &mut State) {
    s.dsp_units = s
        .profile_set
        .active_chain()
        .map_or_default(|c| c.units.clone());
    s.dsp_expanded = (0..s.dsp_units.len()).map(|k| k == 0).collect();
    s.eq_bands_expanded = vec![true; s.dsp_units.len()];
    clear_eq_editor(s);
}

/// Make profile `i` active: reload the live chain from it and push. The previously
/// active profile was already auto-saved by edits, so this just swaps. No-op when `i`
/// is already active or out of range.
pub(crate) fn switch_profile(s: &mut State, i: usize) {
    commit_profile_rename(s);
    if !s.profile_set.switch(i) {
        return;
    }
    load_active_profile_into_ui(s);
    apply_dsp(s);
}

/// Append a new profile with an empty chain and a unique default name, and switch to it.
pub(crate) fn new_profile(s: &mut State) {
    commit_profile_rename(s);
    s.profile_set.add_empty("New profile");
    load_active_profile_into_ui(s);
    apply_dsp(s);
}

/// Duplicate the active profile (its chain) under `"<name> copy"` and switch to the copy.
pub(crate) fn duplicate_profile(s: &mut State) {
    commit_profile_rename(s);
    let base = match s.profile_set.active() {
        Some(p) => format!("{} copy", p.name),
        None => return,
    };
    s.profile_set.duplicate_active(&base);
    load_active_profile_into_ui(s);
    apply_dsp(s);
}

/// Delete the active profile and switch to a neighbour. No-op when only one profile
/// remains, there must always be at least one.
pub(crate) fn delete_profile(s: &mut State) {
    commit_profile_rename(s);
    if !s.profile_set.remove_active() {
        return;
    }
    load_active_profile_into_ui(s);
    apply_dsp(s);
}

/// Set profile `i`'s name, disambiguated against the others, and persist.
pub(crate) fn rename_profile(s: &mut State, i: usize, name: String) {
    if s.profile_set.rename(i, &name) {
        config::save_profiles(&s.profile_set);
    }
}

/// Open the inline rename editor over the switcher for the active profile (seed the
/// buffer from its name, focus + select-all). Mirrors [`start_dsp_rename`].
pub(crate) fn start_profile_rename(s: &mut State) {
    commit_profile_rename(s);
    let current = s.profile_set.active().map_or_default(|p| p.name.clone());
    s.profile_rename_buf = rune::TextEdit::new(current);
    s.profile_rename_buf.focused = true;
    s.profile_rename_buf.anchor = 0;
    s.profile_rename = Some(s.profile_set.active_index());
}

/// Commit the open profile rename: trim the buffer and apply it. A blank buffer keeps
/// the old name (a profile is never nameless). No-op when nothing is being renamed.
pub(crate) fn commit_profile_rename(s: &mut State) {
    let Some(i) = s.profile_rename.take() else {
        return;
    };
    let name = s.profile_rename_buf.text.trim().to_string();
    if !name.is_empty() {
        rename_profile(s, i, name);
    }
}

/// Which numeric column of a band the table's Ableton-style number boxes target.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum NumField {
    Freq,
    Gain,
    Q,
}

/// Drag sensitivity: a 0.1 dB gain step per vertical point dragged.
pub(crate) const GAIN_DRAG_DB_PER_PX: f32 = 0.1;
/// Drag sensitivity: dragging 48 points shifts the frequency one octave.
pub(crate) const FREQ_DRAG_PX_PER_OCTAVE: f32 = 48.0;
/// Drag sensitivity: dragging 90 points doubles (or halves) Q.
pub(crate) const Q_DRAG_PX_PER_DOUBLE: f32 = 90.0;
/// Wheel step: one notch nudges gain 0.5 dB.
pub(crate) const GAIN_SCROLL_DB: f32 = 0.5;
/// Wheel step: one notch shifts the frequency a sixth of an octave (~12%, ≈2^(1/6)).
pub(crate) const FREQ_SCROLL_STEP: f32 = 1.1225;
/// Fine wheel step (Shift held): a 24th of an octave (~3%, ≈2^(1/24)).
pub(crate) const FREQ_SCROLL_STEP_FINE: f32 = 1.0293;

/// Read a band's `field` value (frequency Hz, gain dB, or Q).
pub(crate) fn band_field(b: &Band, field: NumField) -> f32 {
    match field {
        NumField::Freq => b.freq,
        NumField::Gain => b.gain_db,
        NumField::Q => b.q,
    }
}

/// Apply a value to unit `unit`'s band `band` `field` through the right clamped setter.
pub(crate) fn set_eq_band_field(
    s: &mut State,
    unit: usize,
    band: usize,
    field: NumField,
    value: f32,
) {
    match field {
        NumField::Freq => set_eq_band_freq(s, unit, band, value),
        NumField::Gain => set_eq_band_gain(s, unit, band, value),
        NumField::Q => set_eq_band_q(s, unit, band, value),
    }
}

/// The raw text shown when a number opens for editing (no unit suffix): frequency
/// as whole Hz, gain to 0.1 dB, Q to 0.01.
pub(crate) fn edit_text_for(b: &Band, field: NumField) -> String {
    match field {
        NumField::Freq => format!("{:.0}", b.freq),
        NumField::Gain => format!("{:.1}", b.gain_db),
        NumField::Q => format!("{:.2}", b.q),
    }
}

/// Set unit `unit`'s band `band` frequency in Hz (clamped), applying live.
pub(crate) fn set_eq_band_freq(s: &mut State, unit: usize, band: usize, hz: f32) {
    // Defense in depth: `clamp` does not stop a NaN, which would poison the biquad.
    if !hz.is_finite() {
        return;
    }
    if let Some(slot) = band_mut(s, unit, band) {
        slot.freq = hz.clamp(FREQ_MIN, FREQ_MAX);
    }
    apply_dsp(s);
}

/// Set unit `unit`'s band `band` gain in dB (clamped + rounded to 0.1), applying live.
pub(crate) fn set_eq_band_gain(s: &mut State, unit: usize, band: usize, db: f32) {
    // Defense in depth: `clamp` does not stop a NaN, which would poison the biquad.
    if !db.is_finite() {
        return;
    }
    if let Some(slot) = band_mut(s, unit, band) {
        slot.gain_db = (db.clamp(-GAIN_LIMIT_DB, GAIN_LIMIT_DB) * 10.0).round() / 10.0;
    }
    apply_dsp(s);
}

/// Begin an Ableton-style vertical drag on band `i`'s `field`: caches the value at
/// the press so the drag applies absolutely, selects the band, and closes any open
/// inline edit.
pub(crate) fn eq_num_drag_start(s: &mut State, unit: usize, band: usize, field: NumField) {
    commit_eq_edit(s);
    if let Some(b) = unit_bands(s, unit).get(band).copied() {
        s.eq_selected = Some((unit, band));
        s.eq_num_drag = Some((unit, band, field, band_field(&b, field)));
    }
}

/// How much finer a Shift-held number drag is than a plain one (a quarter the
/// travel per point).
pub(crate) const DRAG_FINE_FACTOR: f32 = 0.25;

/// Continue a number drag: `dy` is the pointer's vertical travel since the press
/// (down is positive). Up raises the value; gain is linear, frequency and Q are
/// geometric (constant octaves / doublings per point). Holding Shift fine-tunes by
/// scaling the travel down.
pub(crate) fn eq_num_drag_move(s: &mut State, dy: f32) {
    let Some((unit, band, field, start)) = s.eq_num_drag else {
        return;
    };
    let dy = if s.shift_held {
        dy * DRAG_FINE_FACTOR
    } else {
        dy
    };
    let value = match field {
        NumField::Gain => start - dy * GAIN_DRAG_DB_PER_PX,
        NumField::Freq => start * 2.0f32.powf(-dy / FREQ_DRAG_PX_PER_OCTAVE),
        NumField::Q => start * 2.0f32.powf(-dy / Q_DRAG_PX_PER_DOUBLE),
    };
    set_eq_band_field(s, unit, band, field, value);
}

/// End a number drag.
pub(crate) fn eq_num_drag_end(s: &mut State) {
    s.eq_num_drag = None;
}

/// Nudge band `i`'s `field` one wheel notch (`up` = scroll up = increase), closing
/// any open inline edit. `fine` (Shift held) takes a smaller step for precise tuning.
/// Gain steps linearly; frequency and Q step geometrically.
pub(crate) fn eq_num_scroll(
    s: &mut State,
    unit: usize,
    band: usize,
    field: NumField,
    up: bool,
    fine: bool,
) {
    commit_eq_edit(s);
    let Some(b) = unit_bands(s, unit).get(band).copied() else {
        return;
    };
    s.eq_selected = Some((unit, band));
    let cur = band_field(&b, field);
    let value = match field {
        NumField::Gain => {
            let step = if fine { 0.1 } else { GAIN_SCROLL_DB };
            cur + if up { step } else { -step }
        }
        NumField::Freq => {
            let factor = if fine {
                FREQ_SCROLL_STEP_FINE
            } else {
                FREQ_SCROLL_STEP
            };
            cur * if up { factor } else { 1.0 / factor }
        }
        NumField::Q => {
            let factor = if fine { 1.03 } else { 1.15 };
            cur * if up { factor } else { 1.0 / factor }
        }
    };
    set_eq_band_field(s, unit, band, field, value);
}

/// Open the inline editor for band `i`'s `field` (double-click a value): seeds the
/// buffer with the current value, focuses it, and selects all so the first keystroke
/// replaces it. Commits any already-open edit first.
pub(crate) fn eq_edit_start(s: &mut State, unit: usize, band: usize, field: NumField) {
    commit_eq_edit(s);
    let Some(b) = unit_bands(s, unit).get(band).copied() else {
        return;
    };
    s.eq_selected = Some((unit, band));
    s.eq_edit_buf = rune::TextEdit::new(edit_text_for(&b, field));
    s.eq_edit_buf.focused = true;
    s.eq_edit_buf.anchor = 0; // select-all (caret at end, anchor at start) → typing replaces
    s.eq_edit = Some((unit, band, field));
}

/// Commit the open inline edit: parse the buffer and, if it is a number, apply it to
/// the band's field. A blank or unparseable buffer just closes the editor unchanged.
/// No-op when nothing is being edited.
pub(crate) fn commit_eq_edit(s: &mut State) {
    let Some((unit, band, field)) = s.eq_edit.take() else {
        return;
    };
    if let Ok(value) = s.eq_edit_buf.text.trim().parse::<f32>() {
        // "nan"/"inf" parse Ok as a non-finite f32, and `f32::clamp` passes NaN
        // straight through, so an unchecked value here would reach the real-time
        // biquad and make it output NaN forever (the filter's feedback state never
        // recovers) and persist to the saved profile. Reject it: leave the band at
        // its prior value instead of snapping it anywhere.
        if value.is_finite() {
            set_eq_band_field(s, unit, band, field, value);
        }
    }
}

/// Clamp a band's parameters into the UI's legal ranges (freq/gain/Q), rounding
/// gain to 0.1 dB so the readout and the drag agree.
pub(crate) fn clamp_band(mut b: Band) -> Band {
    b.freq = b.freq.clamp(FREQ_MIN, FREQ_MAX);
    b.gain_db = (b.gain_db.clamp(-GAIN_LIMIT_DB, GAIN_LIMIT_DB) * 10.0).round() / 10.0;
    b.q = b.q.clamp(Q_MIN, Q_MAX);
    b
}

/// Replace unit `unit`'s band `band` wholesale (the graph drag computes frequency +
/// gain together), clamped to the legal ranges.
pub(crate) fn set_eq_band(s: &mut State, unit: usize, band: usize, value: Band) {
    if let Some(slot) = band_mut(s, unit, band) {
        *slot = clamp_band(value);
    }
    apply_dsp(s);
}

/// Set unit `unit`'s band `band` Q (the scroll-wheel / curvature gesture).
pub(crate) fn set_eq_band_q(s: &mut State, unit: usize, band: usize, q: f32) {
    // Defense in depth: `clamp` does not stop a NaN, which would poison the biquad.
    if !q.is_finite() {
        return;
    }
    if let Some(slot) = band_mut(s, unit, band) {
        slot.q = q.clamp(Q_MIN, Q_MAX);
    }
    apply_dsp(s);
}

/// Cycle unit `unit`'s band `band` to the next filter shape (click the handle's type chip).
pub(crate) fn cycle_eq_band_kind(s: &mut State, unit: usize, band: usize) {
    if let Some(slot) = band_mut(s, unit, band) {
        slot.kind = match slot.kind {
            BandKind::LowShelf => BandKind::Peaking,
            BandKind::Peaking => BandKind::HighShelf,
            BandKind::HighShelf => BandKind::LowCut,
            BandKind::LowCut => BandKind::HighCut,
            BandKind::HighCut => BandKind::Notch,
            BandKind::Notch => BandKind::LowShelf,
        };
    }
    apply_dsp(s);
}

/// Set unit `unit`'s band `band` to a specific filter shape (pick from the type chip's
/// right-click dropdown). Like [`cycle_eq_band_kind`] but jumps straight to `kind`.
pub(crate) fn set_eq_band_kind(s: &mut State, unit: usize, band: usize, kind: BandKind) {
    if let Some(slot) = band_mut(s, unit, band) {
        slot.kind = kind;
    }
    apply_dsp(s);
}

/// Enable/disable a single band of unit `unit` (its handle's bypass toggle).
pub(crate) fn set_eq_band_enabled(s: &mut State, unit: usize, band: usize, on: bool) {
    if let Some(slot) = band_mut(s, unit, band) {
        slot.enabled = on;
    }
    apply_dsp(s);
}

/// Add a new bell band at `freq` Hz / `gain_db` dB to unit `unit` (from a
/// double-click on the graph, or the editor's Add button). Returns the new band's
/// index, or `None` if the cap is reached (or `unit` isn't an EQ). Selects the new band.
pub(crate) fn add_eq_band(s: &mut State, unit: usize, freq: f32, gain_db: f32) -> Option<usize> {
    let bands = &mut s
        .dsp_units
        .get_mut(unit)
        .and_then(DspUnit::as_eq_mut)?
        .bands;
    if bands.len() >= MAX_BANDS {
        return None;
    }
    let new = clamp_band(Band {
        kind: BandKind::Peaking,
        freq,
        gain_db,
        q: 1.0,
        enabled: true,
    });
    let i = bands.len();
    bands.push(new);
    s.eq_selected = Some((unit, i));
    apply_dsp(s);
    Some(i)
}

/// Remove unit `unit`'s band `band` (a double-click on its handle, or the editor's
/// remove button).
pub(crate) fn remove_eq_band(s: &mut State, unit: usize, band: usize) {
    let bands = match s.dsp_units.get_mut(unit).and_then(DspUnit::as_eq_mut) {
        Some(eq) => &mut eq.bands,
        None => return,
    };
    if band >= bands.len() {
        return;
    }
    bands.remove(band);
    // Keep the selection/drag valid after the shift.
    s.eq_selected = None;
    s.eq_drag = None;
    apply_dsp(s);
}

/// Import an AutoEQ / Equalizer-APO ParametricEQ profile from `path` into unit
/// `unit`, replacing its bands + preamp and enabling it. No-op if the file is
/// unreadable, has no usable filters, or `unit` isn't an EQ.
pub(crate) fn import_eq(s: &mut State, unit: usize, path: &std::path::Path) {
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    let (preamp, bands) = soul_player_host::parse_autoeq(&text);
    if bands.is_empty() {
        return;
    }
    // Import replaces this unit's bands + preamp and enables it.
    if let Some(eq) = s.dsp_units.get_mut(unit).and_then(DspUnit::as_eq_mut) {
        eq.bands = bands.into_iter().take(MAX_BANDS).map(clamp_band).collect();
        eq.preamp_db = ((preamp.clamp(-GAIN_LIMIT_DB, GAIN_LIMIT_DB)) * 10.0).round() / 10.0;
        eq.enabled = true;
    }
    s.eq_selected = None;
    apply_dsp(s);
}

/// Export EQ unit `unit` to `path` as an AutoEQ / Equalizer-APO ParametricEQ
/// profile (shareable, re-importable here and in Equalizer APO / Peace).
pub(crate) fn export_eq(s: &State, unit: usize, path: &std::path::Path) {
    let Some(eq) = s.dsp_units.get(unit).and_then(DspUnit::as_eq) else {
        return;
    };
    let text = soul_player_host::format_autoeq(eq.preamp_db, &eq.bands);
    let _ = std::fs::write(path, text);
}

/// Export the active audio profile (its name + whole DSP chain) to `path` as the
/// portable JSON the future DAP reads. No-op if serialization or the write fails.
pub(crate) fn export_profile(s: &State, path: &std::path::Path) {
    let Some(profile) = s.profile_set.active() else {
        return;
    };
    if let Ok(json) = config::profile_to_json(profile) {
        let _ = std::fs::write(path, json);
    }
}

/// Import an audio profile from `path` (the portable JSON), appending it as a new
/// profile (its name disambiguated against the others) and switching to it. No-op if
/// the file is unreadable or not a valid profile.
pub(crate) fn import_profile(s: &mut State, path: &std::path::Path) {
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(profile) = config::profile_from_json(&text) else {
        return;
    };
    // Append under a disambiguated name and switch to it (ProfileSet unique-ifies).
    s.profile_set.add_and_select(&profile.name, profile.chain);
    load_active_profile_into_ui(s);
    apply_dsp(s);
}

/// Set unit `unit`'s preamp in dB.
pub(crate) fn set_eq_preamp(s: &mut State, unit: usize, preamp_db: f32) {
    // Defense in depth, matching the band setters: a non-finite preamp would poison
    // the chain's gain. Its only caller today is the bounded slider, so this just
    // keeps the invariant if a text field is ever wired to it.
    if !preamp_db.is_finite() {
        return;
    }
    if let Some(eq) = s.dsp_units.get_mut(unit).and_then(DspUnit::as_eq_mut) {
        eq.preamp_db = preamp_db;
    }
    apply_dsp(s);
}

/// Per-frame poll (wired as `AppSpec::poll`). Drives the title-bar scan-activity
/// pulse (while a scan runs, or a Sources row is showing its "Connecting…"/
/// "Syncing…" loading state) *and* the live EQ spectrum analyzer. Returns
/// whether the view must re-render.
pub(crate) fn spectrum_poll(s: &mut State, now: f64, tx: &mut Tx) -> bool {
    // `now` is Rune's ABSOLUTE frame clock (seconds since launch), not a per-frame
    // delta, see `AppSpec::poll`. Recover the real time this frame covered for the
    // manual, time-based animations (clamped so an idle gap can't teleport them).
    let frame_dt = views::reveal::frame_delta(now, &mut s.reveal_clock);
    // Advance the interpolated playhead while playing so the lyrics highlight + scroll
    // track smoothly between the 8 Hz ticks (each `Tick` snaps it back to the truth).
    if s.playing {
        s.playhead_interp += f64::from(frame_dt);
    }
    // Keep the title bar's maximize/restore glyph honest. Piggybacks on frames
    // that were going to happen anyway and never ASKS for one: maximizing,
    // restoring or going full screen always resizes the window, which draws a
    // frame, which runs this, so the glyph updates without an idle app ticking
    // the CPU just to watch a window flag.
    sync_window_maximized(s);
    // Title-bar activity: while a library scan is in flight, OR a Sources row
    // is showing its own "Connecting…"/"Syncing…" loading state (a remote
    // with no health probe yet, or a reconnect/resync in flight), keep the
    // frame clock ticking and breathe the shared activity icon's pulse
    // (`remote_loading_line` reads the same `scan_anim`), independent of the
    // spectrum, so the pill animates even when nothing is playing. The phase
    // rides the absolute clock directly (a constant real-time rate), bounded
    // modulo to stay finite and f32-precise over a long scan.
    let scanning = s.scan_progress.is_some()
        || !s.scanning_sources.is_empty()
        || s.artwork_crop_busy
        || s.flash.is_running()
        || s.import.is_running()
        || s.format.is_running()
        || views::settings::any_remote_row_is_loading(s);
    if scanning {
        s.scan_anim = (now as f32) % 1000.0;
        tx.wake_after(std::time::Duration::from_millis(16));
    }
    // Advance the sidebar nav fade+collapse reveal toward each item's visibility,
    // so a Settings toggle glides (fade, then collapse) instead of snapping.
    let mut nav_animating = false;
    for def in views::sidebar::NAV_DEFS {
        let shown = s.nav_visible(def.id);
        let progress = s
            .nav_reveal
            .entry(def.id)
            .or_insert(if shown { 1.0 } else { 0.0 });
        if views::reveal::tick(progress, shown, frame_dt) {
            nav_animating = true;
        }
    }
    if nav_animating {
        tx.wake_after(std::time::Duration::from_millis(16));
    }
    // The Albums genre-filter chips fade+collapse the SAME way (reuse `reveal`), so
    // toggling Filters off fades the chips out at full height first, then collapses
    // the space, instead of the row vanishing instantly. Its own f32 (resting at 0 =
    // closed), NOT a `nav_reveal` entry whose default would be 1 (shown).
    let chips_animating = views::reveal::tick(
        &mut s.albums_filters_reveal,
        s.albums_filters_open,
        frame_dt,
    );
    if chips_animating {
        tx.wake_after(std::time::Duration::from_millis(16));
    }
    // Now Playing cover/backdrop crossfade: start a fade when the track changes, then step it to
    // completion. Driven here (not by a rune `.transition`/spring) because every backend event
    // commits with `tx.instant()`, which snaps spring-based animations; a progress we step ourselves
    // every frame always glides. See the `reveal` module for the same rationale.
    let np_animating = tick_np_crossfade(s, frame_dt);
    if np_animating {
        tx.wake_after(std::time::Duration::from_millis(16));
    }
    // Auto-scroll the lyrics to keep the active line centred while a lyrics surface is open.
    let lyrics_scrolling = lyrics_scroll_poll(s, tx, frame_dt);
    let scroll_restoring = scroll_restore_poll(s, tx);
    // A hovered custom cover animates: keep ~60 Hz frames flowing while one is hovered so its GIF
    // plays smoothly (Rune advances the frames; this just keeps the on-demand renderer awake).
    let cover_hover_animating = s
        .hovered_cover
        .as_deref()
        .is_some_and(|p| s.media.path_is_animated(p));
    // The full-screen cover viewer and the Now Playing hero play an animated custom-GIF cover
    // continuously (no hover), so keep frames flowing while either is showing one.
    let viewer_cover_playing = matches!(
        s.cover_viewer.as_ref(),
        Some(crate::views::detail_page::HeroArt::Image { path, .. })
            if s.media.path_is_animated(path)
    );
    let np_cover_playing = s.route == crate::Route::NowPlaying
        && views::now_playing::hero_animated_cover(s, s.now_playing_id).is_some();
    if cover_hover_animating || viewer_cover_playing || np_cover_playing {
        tx.wake_after(std::time::Duration::from_millis(16));
    }
    // Cold-Tracks skeleton: while the landing page's rich rows have not painted for the current
    // library (a fresh launch or a post-rescan structural change), keep a frame flowing so the
    // instant skeleton flips to the real rows next frame. A no-op once warm, during a scan, or off
    // the Tracks route, so it never ticks the CPU idly.
    let tracks_settling = s.route == Route::Library && s.settle_tracks_skeleton();
    if tracks_settling {
        tx.wake_after(std::time::Duration::from_millis(16));
    }
    spectrum_poll_inner(s, now, tx)
        || scanning
        || nav_animating
        || chips_animating
        || np_animating
        || lyrics_scrolling
        || scroll_restoring
        || cover_hover_animating
        || viewer_cover_playing
        || np_cover_playing
        || tracks_settling
}

/// Re-apply a back-nav's saved scroll offset once the target list has remounted. The
/// list is not mounted the frame `go_back` runs (the view rebuilds after this poll), so
/// re-issue `scroll_to_instant` each frame while the request stands and the target list
/// is the active route; release it when the viewport reports it reached the offset (within
/// 1px) or the small frame budget runs out (the clamp case: the list shrank, so the max
/// offset is below the target and it never matches). Returns whether it asked for a redraw.
pub(crate) fn scroll_restore_poll(s: &mut State, tx: &mut Tx) -> bool {
    let Some((key, y, frames)) = s.pending_scroll_restore else {
        return false;
    };
    // Navigated elsewhere before the restore landed: abandon it.
    if crate::scroll::scroll_key_for(s.route) != Some(key) {
        s.pending_scroll_restore = None;
        return false;
    }
    tx.scroll_to_instant(key, 0.0, y);
    let reached = crate::scroll::offset(key).is_some_and(|cur| (cur - y).abs() <= 1.0);
    if reached || frames <= 1 {
        s.pending_scroll_restore = None;
    } else {
        s.pending_scroll_restore = Some((key, y, frames - 1));
        tx.wake_after(std::time::Duration::from_millis(16));
    }
    true
}

/// Per-frame fraction the lyrics scroll closes toward its target (an exponential
/// approach, no overshoot): the rate in the `1 - e^(-rate*dt)` step. ~9 settles the
/// glide in roughly a third of a second.
const LYRIC_SCROLL_RATE: f32 = 9.0;

/// Auto-scroll the lyrics to keep the active line centred (Spotify-style), stepped by
/// hand so it GLIDES smoothly. Backend ticks commit with `tx.instant()`, which snaps
/// rune's own scroll glide, so (like the Now Playing crossfade above) we spring the
/// offset ourselves: the pure view stashes the offset that centres the active line in
/// `lyrics_target_y`, and this eases `lyrics_scroll_y` toward it and applies it with an
/// INSTANT `scroll_to_y` each frame. Acts only on a lyrics surface with SYNCED lyrics;
/// the first frame after a track change / entry snaps (primed), later frames glide.
/// Returns whether it asked for a redraw.
pub(crate) fn lyrics_scroll_poll(s: &mut State, tx: &mut Tx, frame_dt: f32) -> bool {
    let scope = match s.route {
        Route::Lyrics => Some(crate::views::lyrics::PAGE_SCROLL_KEY),
        // The Now Playing embed puts the lyrics in the page's OWN free scroll (no
        // auto-follow surface to drive); fall through to the highlight-only path below.
        Route::NowPlaying => None,
        _ => {
            s.lyrics_scroll_primed = false;
            return false;
        }
    };
    // The active line, computed here too so a CHANGE forces a view rebuild (for the new
    // highlight + a fresh centre target). Between changes the lyric list is NOT rebuilt,
    // only the scroll offset repaints, which is what keeps the glide cheap.
    let active = match s.lyrics.current() {
        Some(l) if l.is_synced() => crate::views::lyrics::active_line(s, l),
        _ => {
            s.lyrics_scroll_primed = false;
            return false;
        }
    };
    let active_changed = active != s.lyrics_active;
    s.lyrics_active = active;
    let Some(scope) = scope else {
        // Now Playing: the lyrics live in the page's free scroll, so just keep the
        // active-line highlight live (redraw on a line change) and leave scrolling to the
        // user.
        if s.playing {
            tx.wake_after(std::time::Duration::from_millis(16));
        }
        return active_changed;
    };
    // Paused by a manual scroll: keep the highlight current (re-render on a line change)
    // but DO NOT follow -- leave the viewport where the user put it until they click a
    // line to resume (a track change also resumes, reset in the Tick handler).
    if !s.lyrics_autoscroll {
        if s.playing {
            tx.wake_after(std::time::Duration::from_millis(16));
        }
        return active_changed;
    }
    let target = s.lyrics_target_y.get();
    let was_primed = s.lyrics_scroll_primed;
    if was_primed {
        let a = 1.0 - (-LYRIC_SCROLL_RATE * frame_dt).exp();
        s.lyrics_scroll_y += (target - s.lyrics_scroll_y) * a;
    } else {
        s.lyrics_scroll_y = target;
        s.lyrics_scroll_primed = true;
    }
    let moving = (target - s.lyrics_scroll_y).abs() > 0.5;
    // Repaint the viewport only while the scroll is actually moving (or the first snap);
    // a settled scroll needs no per-frame `scroll_to_y`, so idle playback does not churn.
    if moving || !was_primed {
        tx.scroll_to_y(scope, s.lyrics_scroll_y);
    }
    if s.playing || moving {
        tx.wake_after(std::time::Duration::from_millis(16));
    }
    // Re-render the lyric list ONLY on an active-line change (or the first frame); the
    // scroll glide between changes just repaints the moved viewport, no rebuild.
    active_changed || !was_primed
}

/// Seconds for the Now Playing cover/backdrop crossfade (fade phase).
const NP_FADE_SECS: f32 = 0.34;
/// Longest the crossfade holds for the incoming cover to decode before it fades anyway, so a cover
/// whose art never lands can't pin the old one (or keep waking) forever.
const NP_COVER_WAIT_CAP: f32 = 3.0;
/// Seconds for the hero blur-up sharpen (the high-res tier fading in over the low-res one).
const NP_SHARP_SECS: f32 = 0.3;

/// Advance the Now Playing crossfade. When `now_playing_id` changes: if the new track shares the
/// SAME cover source (e.g. skipping within an album) just swap it with NO fade; otherwise move the
/// old cover to `prev` and restart the fade. Then step `np_cover_fade` 0->1 by one frame of `dt`.
/// Returns true while still fading, so the caller's poll keeps requesting frames.
pub(crate) fn tick_np_crossfade(s: &mut State, dt: f32) -> bool {
    if s.now_playing_id != s.np_cover_shown {
        if np_covers_match(s, s.np_cover_shown, s.now_playing_id) {
            // Same cover source (e.g. another track on the same album): keep `np_cover_shown`
            // where it is so the hero cover stays a decoded cache HIT and never blinks through a
            // re-decode. Only the title/artist change, and those follow the live `now_playing_id`
            // in `cover_hero`. End any in-progress fade so the current cover shows fully.
            s.np_cover_prev = None;
            s.np_cover_fade = 1.0;
        } else {
            // Different cover source: cross-dissolve the old cover out to reveal the new, and reset
            // the blur-up so the new cover sharpens in from its low-res tier.
            s.np_cover_prev = s.np_cover_shown;
            s.np_cover_shown = s.now_playing_id;
            s.np_cover_fade = 0.0;
            s.np_cover_wait = 0.0;
            s.np_sharp = 0.0;
        }
    }
    let mut animating = false;
    if s.np_cover_fade < 1.0 {
        // Hold the crossfade (old cover stays fully opaque on top) until the INCOMING cover has a
        // decoded tier to show, so the old never fades out into a not-yet-decoded, dark new one.
        // The incoming cover is requested by the hero (and the queue) each frame, so it lands soon;
        // keep ticking meanwhile. A fresh fade-in (no outgoing cover) never needs to hold, and the
        // hold is bounded so a cover whose art never decodes still releases.
        if s.np_cover_prev.is_some()
            && !s.np_cover_ready.get()
            && s.np_cover_wait < NP_COVER_WAIT_CAP
        {
            s.np_cover_wait += dt;
            animating = true;
        } else {
            s.np_cover_fade = (s.np_cover_fade + dt / NP_FADE_SECS).min(1.0);
            animating |= s.np_cover_fade < 1.0;
        }
    }
    // Blur-up sharpen: fade the sharp (high-res) tier in over the soft (low-res) one, but only once
    // the sharp tier is actually present (else wait for its off-thread decode to land, which wakes
    // us), so the cover visibly resolves from low to high resolution instead of popping.
    if s.np_sharp < 1.0 && s.np_sharp_ready.get() {
        s.np_sharp = (s.np_sharp + dt / NP_SHARP_SECS).min(1.0);
        animating |= s.np_sharp < 1.0;
    }
    animating
}

/// Whether tracks `a` and `b` show the SAME cover (so a change between them needs no crossfade and
/// the hero just holds its decoded cache hit). Holds when they resolve to the same [`cover_request`]
/// (same-album arted tracks share one `AlbumCover` key, art-less same-album tracks share one
/// `Generated` seed), AND as a fallback when both are in the same album with a real cover even
/// though they route to distinct per-track `TrackCover`s: that happens on an EPHEMERAL source (no
/// durable `album_ref`), where every track of one album still shows that album's shared cover, so
/// skipping between them must not re-fade. Different albums differ on both tests and cross-dissolve.
/// Robust for remote too (a remote album's tracks share its `AlbumCover`). `None`/`None` matches.
fn np_covers_match(s: &State, a: Option<u32>, b: Option<u32>) -> bool {
    use crate::media::MediaRequest;
    use crate::views::player::cover_request;
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            if a == b {
                return true;
            }
            let (ra, rb) = (cover_request(s, a), cover_request(s, b));
            if ra == rb {
                return true;
            }
            // Same album, both real art, but per-track requests (ephemeral source): one shared album
            // cover, so hold. A `Generated` request means genuinely art-less, which the seed compare
            // above already settled, so exclude it here.
            match (s.track(a), s.track(b)) {
                (Some(ta), Some(tb)) => {
                    ta.album_key == tb.album_key
                        && !matches!(ra, MediaRequest::Generated(_))
                        && !matches!(rb, MediaRequest::Generated(_))
                }
                _ => false,
            }
        }
        _ => false,
    }
}

/// The EQ spectrum half of [`spectrum_poll`] (kept separate so the scan-activity
/// pulse composes cleanly with its several early returns).
pub(crate) fn spectrum_poll_inner(s: &mut State, _now: f64, tx: &mut Tx) -> bool {
    // An open inline number editor: once it loses focus (click elsewhere, or Escape),
    // commit what was typed and close it. Keep a slow tick alive while it is focused so
    // that blur is noticed even when nothing is playing.
    if s.eq_edit.is_some() {
        if s.eq_edit_buf.focused {
            tx.wake_after(std::time::Duration::from_millis(50));
        } else {
            commit_eq_edit(s);
            return true;
        }
    }
    // Same blur-commit for the inline unit-rename editor: once its buffer loses focus
    // (click elsewhere, or Escape), commit the typed name and close it.
    if s.dsp_rename.is_some() {
        if s.dsp_rename_buf.focused {
            tx.wake_after(std::time::Duration::from_millis(50));
        } else {
            commit_dsp_rename(s);
            return true;
        }
    }
    // Same blur-commit for the inline PROFILE-rename editor: once its buffer loses
    // focus (click elsewhere, or Escape) commit the typed name and close it, so a
    // rename started then clicked away from doesn't strand the field open (which also
    // left the profile switcher inaccessible and the typed name neither saved nor
    // discarded). Mirrors `eq_edit` / `dsp_rename` above.
    if s.profile_rename.is_some() {
        if s.profile_rename_buf.focused {
            tx.wake_after(std::time::Duration::from_millis(50));
        } else {
            commit_profile_rename(s);
            return true;
        }
    }
    // Same blur-commit for the sync popover's typed offset: once its field loses focus
    // (click away, close the popover, Escape) commit the parsed seconds and close it.
    if s.lyrics_sync_editing {
        if s.lyrics_sync_buf.focused {
            tx.wake_after(std::time::Duration::from_millis(50));
        } else {
            crate::commit_lyrics_sync(s);
            return true;
        }
    }
    let visible = matches!(s.route, Route::Settings) && s.settings_tab == SettingsTab::Audio;
    if !(visible && s.playing) {
        if s.spectrum.is_empty() {
            return false;
        }
        s.spectrum.clear();
        s.spectrum_seq = 0;
        return true;
    }
    // Keep the frame clock ticking while the analyzer is on screen.
    tx.wake_after(std::time::Duration::from_millis(16));
    let (seq, cols) = s.host.spectrum();
    if seq == s.spectrum_seq {
        return false; // no new FFT since last frame, nothing to redraw
    }
    s.spectrum_seq = seq;
    s.spectrum = cols.to_vec();
    true
}

/// The on-disk token for a managed-library strategy (inverse of the `"move"`
/// mapping in [`State::new`]).
pub(crate) fn strategy_as_config(strategy: Strategy) -> &'static str {
    match strategy {
        Strategy::Copy => "copy",
        Strategy::Move => "move",
    }
}

/// Set + persist the managed-library destination folder (Settings → Music Data).
/// `None` clears it (unset). Save-only: the actual copy/move "Add music…" flow is
/// separate, so this never touches the host.
pub(crate) fn set_managed_dest(s: &mut State, dest: Option<PathBuf>) {
    s.managed_dest = dest;
    config::save_managed_library(
        s.managed_dest.as_deref(),
        &s.managed_template,
        strategy_as_config(s.managed_strategy),
    );
}

/// Set + persist the managed-library template preset (by id).
pub(crate) fn set_managed_template(s: &mut State, template_id: &str) {
    s.managed_template = template_id.to_string();
    config::save_managed_library(
        s.managed_dest.as_deref(),
        &s.managed_template,
        strategy_as_config(s.managed_strategy),
    );
}

/// Settings → Layout: keep the current multi-disc choice, swap the layout.
pub(crate) fn set_managed_layout(s: &mut State, layout: &str) {
    let (_, disc_folders) = organize_job::split_template_id(&s.managed_template);
    set_managed_template(s, &organize_job::compose_template_id(layout, disc_folders));
}

/// Settings → Multi-disc albums: keep the current layout, set the disc layout.
pub(crate) fn set_managed_disc_folders(s: &mut State, disc_folders: bool) {
    let layout = organize_job::split_template_id(&s.managed_template)
        .0
        .to_string();
    set_managed_template(s, &organize_job::compose_template_id(&layout, disc_folders));
}

/// Set + persist the managed-library file strategy (Copy / Move).
pub(crate) fn set_managed_strategy(s: &mut State, strategy: Strategy) {
    s.managed_strategy = strategy;
    config::save_managed_library(
        s.managed_dest.as_deref(),
        &s.managed_template,
        strategy_as_config(s.managed_strategy),
    );
}

// ── Organize flow transitions ────────────────────────────────────────────────
//
// Pure phase transitions for the "Add music → organize" modal, each setting
// `State::organize`. They carry no IO: the "Add music…" worker posts
// `organize_ready` with its `organize_job::plan_import` result, the apply worker
// (spawned by `organize_confirm`) posts `organize_progress` / `organize_finish`
// from `organize_job::run_apply`, and the modal buttons drive `organize_begin` /
// `organize_confirm` / `organize_dismiss`. Driving these directly is the whole
// headless-testable surface.

/// Open the modal in its scanning/planning phase (the "Add music…" menu entry).
pub(crate) fn organize_begin(s: &mut State) {
    s.organize = Some(OrganizePhase::Planning);
}

/// Planning → Confirm: a computed plan (made with the stored `template_id`) is
/// ready for the user to review.
// Posted from the `organize_job::plan_import` worker (the "Add music…" menu handler).
pub(crate) fn organize_ready(s: &mut State, plan: organize::OrganizePlan, template_id: &str) {
    s.organize = Some(OrganizePhase::confirm(plan, template_id));
}

/// Enter the Applying phase at 0 / `total` (progress ticks in via
/// [`organize_progress`]).
pub(crate) fn organize_apply_begin(s: &mut State, total: usize) {
    s.organize = Some(OrganizePhase::Applying {
        done: 0,
        total,
        current: String::new(),
    });
}

/// Update the Applying phase with the latest per-entry progress.
// Posted from the `organize_job::run_apply` progress callback (see `organize_confirm`).
pub(crate) fn organize_progress(s: &mut State, done: usize, total: usize, current: String) {
    s.organize = Some(OrganizePhase::Applying {
        done,
        total,
        current,
    });
}

/// Applying → Done: the run finished with this outcome tally.
// Posted when the `organize_job::run_apply` worker completes (see `organize_confirm`).
pub(crate) fn organize_finish(s: &mut State, summary: organize::Summary) {
    s.organize = Some(OrganizePhase::done(summary));
}

/// Close the modal (Cancel / Close, an outside press, or Escape), the flow is
/// idle again.
pub(crate) fn organize_dismiss(s: &mut State) {
    s.organize = None;
}

/// Confirm → Applying, the Confirm button's action: take the reviewed plan out of
/// the modal state, enter the `Applying { 0, total, "" }` phase, then, when an
/// `app_handle` is present (a real run), spawn a worker that applies the plan,
/// streaming progress back per entry and finishing with the summary. The worker
/// [holds the watcher's rescans](soul_player_host::PlayerHandle::hold_rescans) so
/// no scan sees a half-applied move, [records the move journal](record_move_journals)
/// for in-root moves so the next scan keeps each track's uid, registers the
/// destination as a watched source, then (post-rescan) re-keys user data for
/// cross-root moves ([`organize_cross_root_rekey`]) and carries the albums' custom
/// covers to their new identities ([`carry_album_covers`]). With no handle (headless
/// tests) it stays the pure Confirm → Applying transition, writing nothing to disk.
pub(crate) fn organize_confirm(s: &mut State) {
    // Only act from Confirm; take the plan so the worker owns it. Anything else is
    // restored untouched.
    let plan = match s.organize.take() {
        Some(OrganizePhase::Confirm { plan, .. }) => plan,
        other => {
            s.organize = other;
            return;
        }
    };
    organize_apply_begin(s, plan.entries.len());
    let Some(handle) = s.app_handle.clone() else {
        // No handle (tests): the modal is in Applying; do not touch the filesystem.
        return;
    };
    let host = s.host.clone();
    let dest = plan.dest_root.clone();
    // Snapshots taken while the source files are still in the library (they move
    // next): the albums with custom covers, and each moved track's stable source
    // identity (so a cross-root move can re-point playlists/covers at where it
    // landed). The configured roots are captured for the move journal.
    let cover_carry = organize_cover_carry(s, &plan);
    let move_refs = organize_move_refs(s, &plan);
    let roots = s.host.watched_folders();
    std::thread::spawn(move || {
        // No background rescan may observe the move half-done (a file gone from its
        // old path, not yet at the new one), which would churn uids into ghosts.
        let hold = host.hold_rescans(&roots);
        // The progress callback clones the handle per entry and posts an update,
        // that stream drives the Applying modal's `done / total` + current line.
        let summary = organize_job::run_apply(&plan, |pr| {
            let h = handle.clone();
            h.update(move |s: &mut State, _tx: &mut Tx| {
                organize_progress(s, pr.done, pr.total, pr.current.display().to_string());
            });
        });
        // Record the in-root moves in the journal BEFORE the reconciling rescan, so
        // the next scan keeps each moved track's uid instead of ghosting it (only the
        // files that actually moved, per `summary.moved_files`).
        record_move_journals(&roots, &summary);
        // Watch the destination so the just-moved files show up in the library; a
        // direct rescan, so the hold does not suppress it and it clears the hold's
        // dirty set (making the drop a no-op rather than a redundant second scan).
        let watch = host.add_folder(&dest).ok();
        drop(hold);
        handle.update(move |s: &mut State, _tx: &mut Tx| {
            if let Some(up) = watch {
                apply_and_save(s, up);
            }
            // Post-rescan, against the live library: a cross-root move re-points
            // playlists at where it landed and auto-purges the source ghost it left;
            // every move/copy carries its album's custom cover to its new identity.
            organize_cross_root_rekey(s, &move_refs, &summary);
            carry_album_covers(s, &cover_carry, &plan);
            organize_finish(s, summary);
        });
    });
}

/// One custom album cover an organize run carries to the album's new identity.
/// Snapshotted before the plan runs (while the album is still in the library);
/// its destination identity is resolved AFTER the rescan from where its
/// representative track landed (an in-root move keeps the album uid, so the carry
/// is a no-op; a cross-root move or a copy makes a new album uid to carry onto).
pub(crate) struct CoverCarry {
    /// The album's identity before the move (it has a custom cover).
    old: covers::AlbumIdentity,
    /// The source path of the album's representative track, used after the rescan
    /// to find the album's new identity at the destination.
    rep_src: PathBuf,
    /// Move re-keys the cover; Copy copies it (the source album stays).
    moved: bool,
}

/// The library track locator of local file `path` (as the host builds it).
pub(crate) fn local_locator(path: &std::path::Path) -> soul_player_host::TrackLocator {
    soul_player_host::TrackLocator::Local {
        path: path.to_string_lossy().replace('\\', "/"),
    }
}

/// A move-pair key for matching `summary.moved_files` entries against the plan
/// snapshot: the path separator-normalized, as [`local_locator`] builds it.
pub(crate) fn move_key(path: &std::path::Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// `p` relative to `root` (only when `p` is strictly under `root`), `/`-separated
/// and in the on-disk case, the form the move journal records. `None` when `p` is
/// not under `root` (so a cross-root pair is never journaled). Matches components
/// case-insensitively on Windows, like the host's `same_root`, so a configured
/// root whose stored case differs from the on-disk case still strips.
pub(crate) fn rel_under(root: &std::path::Path, p: &std::path::Path) -> Option<String> {
    let mut rc = root.components();
    let mut pc = p.components();
    loop {
        match rc.next() {
            // `root` fully matched: the remaining `p` components are the relative
            // path (kept in `p`'s on-disk case, which the journal records).
            None => {
                let parts: Vec<String> = pc
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect();
                return (!parts.is_empty()).then(|| parts.join("/"));
            }
            Some(r) => {
                let pcomp = pc.next()?; // `p` shorter than `root` -> not under it
                if !components_match(pcomp.as_os_str(), r.as_os_str()) {
                    return None;
                }
            }
        }
    }
}

/// Whether two path components are the same, case-insensitively on Windows (the
/// case-insensitive filesystem), case-sensitively elsewhere. Mirrors the host's
/// `same_root` / `path_under` so the app attributes paths to roots the same way
/// the watcher and scanner do.
pub(crate) fn components_match(a: &std::ffi::OsStr, b: &std::ffi::OsStr) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// Whether `p` is within `root` (equal to, or under, it), matched component-wise
/// and case-insensitively on Windows. `None`-free sibling of [`rel_under`] for a
/// pure containment test.
pub(crate) fn path_within(p: &std::path::Path, root: &std::path::Path) -> bool {
    let mut rc = root.components();
    let mut pc = p.components();
    loop {
        match rc.next() {
            None => return true, // every `root` component matched
            Some(r) => match pc.next() {
                None => return false, // `p` shorter than `root`
                Some(x) if components_match(x.as_os_str(), r.as_os_str()) => {}
                Some(_) => return false,
            },
        }
    }
}

/// The configured root that contains `p` (the longest matching one, so a nested
/// root wins), or `None` if `p` is under none. Case-insensitive on Windows.
pub(crate) fn containing_root<'a>(
    roots: &'a [PathBuf],
    p: &std::path::Path,
) -> Option<&'a PathBuf> {
    roots
        .iter()
        .filter(|r| path_within(p, r))
        .max_by_key(|r| r.components().count())
}

/// Whether a move from `src` to `dst` stays within a single configured root, i.e.
/// SOME configured root contains BOTH ends. Such a move kept its uid via the move
/// journal, so it is never cross-root re-keyed. Framed as "a common containing
/// root exists" (not "the most-specific root of each end is equal") so a
/// destination nested inside a source root, e.g. a managed-library folder picked
/// inside an already-configured source, is correctly treated as in-root rather
/// than misclassified as cross-root by the more-specific nested root.
pub(crate) fn move_is_in_root(
    roots: &[PathBuf],
    src: &std::path::Path,
    dst: &std::path::Path,
) -> bool {
    roots
        .iter()
        .any(|r| path_within(src, r) && path_within(dst, r))
}

/// Each moved audio track's stable source `TrackRef`, keyed by its source path,
/// captured while the source files are still in the library. Only MOVE entries
/// that resolve to a live library track (i.e. under a configured local root) are
/// captured; a fresh import from an unconfigured folder has no prior identity to
/// carry, so it is simply absent.
pub(crate) fn organize_move_refs(
    s: &State,
    plan: &organize::OrganizePlan,
) -> std::collections::HashMap<String, soul_player_host::TrackRef> {
    let moving: Vec<&organize::PlanEntry> = plan
        .entries
        .iter()
        .filter(|e| e.kind == organize::EntryKind::Audio && e.action == organize::Action::Move)
        .collect();
    if moving.is_empty() {
        return std::collections::HashMap::new();
    }
    let locs: Vec<soul_player_host::TrackLocator> =
        moving.iter().map(|e| local_locator(&e.src)).collect();
    let ids = s.host.resolve_locators(&locs);
    moving
        .iter()
        .zip(ids)
        .filter_map(|(e, id)| {
            let tref = s.host.persistent_ref(id?)?;
            Some((move_key(&e.src), tref))
        })
        .collect()
}

/// Record the organizer's in-root moves in each configured root's move journal,
/// BEFORE the reconciling rescan consumes it, so the next scan keeps each moved
/// track's uid exactly instead of ghosting the old path and minting a new uid.
/// Only pairs with BOTH ends under the same root `R` are recorded for `R` (a
/// cross-root move is reconciled by re-key instead), and only files that ACTUALLY
/// moved (`summary.moved_files`) are recorded, never one a failed/partial apply
/// left in place. A record failure is logged; the scan then falls back to its
/// audio-key matching.
pub(crate) fn record_move_journals(roots: &[PathBuf], summary: &organize::Summary) {
    for root in roots {
        let pairs: Vec<(String, String)> = summary
            .moved_files
            .iter()
            .filter_map(|(src, dst)| Some((rel_under(root, src)?, rel_under(root, dst)?)))
            .collect();
        if pairs.is_empty() {
            continue;
        }
        let refs: Vec<(&str, &str)> = pairs
            .iter()
            .map(|(o, n)| (o.as_str(), n.as_str()))
            .collect();
        if let Err(e) = soul_player_host::journal::record(root, &refs) {
            tracing::warn!(
                ?root,
                error = %e,
                "could not record organizer moves in the journal; the rescan falls back to audio-key matching"
            );
        }
    }
}

/// Re-key user data for every CROSS-ROOT move after the rescan (D4): a file that
/// left source `A` for destination `B` gained a fresh identity under `B`, so
/// re-point its playlist entries at the new `TrackRef` ([`PlaylistStore::rekey`])
/// and AUTO-PURGE exactly the ghost it left in `A` (and no other ghost). An
/// in-root move (both ends under one root) kept its uid via the journal, so it is
/// skipped; loudness needs nothing (audio key); covers are carried by
/// [`carry_album_covers`]. Runs against the live post-rescan library.
pub(crate) fn organize_cross_root_rekey(
    s: &mut State,
    move_refs: &std::collections::HashMap<String, soul_player_host::TrackRef>,
    summary: &organize::Summary,
) {
    if move_refs.is_empty() {
        return;
    }
    // The configured set now includes the destination root (add_folder ran).
    let roots = s.host.watched_folders();
    // Collect the actions first (immutable host borrows), then apply them (mutable
    // playlist + cover-store borrows), so the two never overlap.
    let mut rekeys: Vec<(
        soul_player_host::TrackRef,
        soul_player_host::TrackRef,
        PathBuf,
    )> = Vec::new();
    for (src, dst) in &summary.moved_files {
        let Some(&from) = move_refs.get(&move_key(src)) else {
            continue; // not a tracked library move (a fresh import)
        };
        // In-root (some configured root contains BOTH ends): the journal preserved
        // the uid, nothing to re-key or purge. Robust to a destination nested in a
        // source root (that source root is the common one).
        if move_is_in_root(&roots, src, dst) {
            continue;
        }
        // The source must be a configured root for its ghost to live there.
        let Some(src_root) = containing_root(&roots, src).cloned() else {
            continue;
        };
        let Some(to) = s.host.persistent_ref_of_path(dst) else {
            continue; // the move did not land (failed/partial): leave the ref as-is
        };
        rekeys.push((from, to, src_root));
    }
    for (from, to, src_root) in rekeys {
        s.playlists.rekey(from, to);
        // Auto-purge EXACTLY the ghost this move left in A (its uid now lives under
        // B). Nothing else in A is ever auto-purged. Best-effort: a failed persist
        // just re-applies the purge on the next scan (the move's own rescan already
        // ran), so log and carry on rather than surface it to the user.
        let purged = s
            .host
            .purge_ghosts(&src_root, &[from.uid])
            .unwrap_or_else(|e| {
                tracing::warn!(
                    ?src_root,
                    ghost_uid = from.uid,
                    error = ?e,
                    "cross-root auto-purge could not persist; it re-applies next scan"
                );
                0
            });
        tracing::info!(
            ?src_root,
            ghost_uid = from.uid,
            purged,
            "cross-root organize move: re-keyed playlists and auto-purged the source ghost"
        );
    }
}

/// The custom album covers `plan` must carry: for each library album with a cover
/// whose representative track ([`identity_rep`]) the plan copies or moves, its
/// current identity and the source path of that track (to find where it lands).
/// Computed before the plan runs, while the source files are still in the library;
/// the destination identity is resolved after the rescan by [`carry_album_covers`].
pub(crate) fn organize_cover_carry(s: &State, plan: &organize::OrganizePlan) -> Vec<CoverCarry> {
    let placing: Vec<&organize::PlanEntry> = plan
        .entries
        .iter()
        .filter(|e| {
            e.kind == organize::EntryKind::Audio
                && matches!(e.action, organize::Action::Copy | organize::Action::Move)
        })
        .collect();
    if placing.is_empty() {
        return Vec::new();
    }
    let locs: Vec<soul_player_host::TrackLocator> =
        placing.iter().map(|e| local_locator(&e.src)).collect();
    let by_id: std::collections::HashMap<u32, &organize::PlanEntry> = s
        .host
        .resolve_locators(&locs)
        .into_iter()
        .zip(&placing)
        .filter_map(|(id, e)| Some((id?, *e)))
        .collect();
    let albums = s.grouped_albums();
    albums
        .iter()
        .filter(|a| {
            s.media
                .has_custom(&views::detail_page::entity_of_album(&a.identity))
        })
        .filter_map(|a| {
            let rep = identity_rep(a);
            let entry = by_id.get(&rep)?;
            Some(CoverCarry {
                old: a.identity.clone(),
                rep_src: entry.src.clone(),
                moved: entry.action == organize::Action::Move,
            })
        })
        .collect()
}

/// Carry each snapshotted custom album cover to the album's identity AFTER the
/// rescan: resolve where its representative track landed to the album's new
/// identity in the live library, then a Move re-keys the cover
/// (`MediaCache::rekey_custom`, a no-op when an in-root move kept the same
/// uid), a Copy copies it, and neither ever overwrites a cover the new identity
/// already has. A move that did not land (failed/partial) resolves to nothing and
/// is skipped.
pub(crate) fn carry_album_covers(
    s: &mut State,
    carry: &[CoverCarry],
    plan: &organize::OrganizePlan,
) {
    if carry.is_empty() {
        return;
    }
    // Resolve each carry's destination identity first (immutable host + grouping
    // borrows), then mutate the cover store, so the two borrows never overlap.
    let resolved: Vec<(covers::AlbumIdentity, covers::AlbumIdentity, bool)> = {
        let albums = s.grouped_albums();
        carry
            .iter()
            .filter_map(|c| {
                let dst = plan
                    .entries
                    .iter()
                    .find(|e| e.src == c.rep_src)
                    .map(|e| e.dst.clone())?;
                let new_id = s
                    .host
                    .resolve_locators(&[local_locator(&dst)])
                    .into_iter()
                    .next()
                    .flatten()?;
                let new = albums
                    .iter()
                    .find(|a| a.ids.contains(&new_id))
                    .map(|a| a.identity.clone())?;
                Some((c.old.clone(), new, c.moved))
            })
            .collect()
    };
    for (old, new, moved) in resolved {
        let old_entity = views::detail_page::entity_of_album(&old);
        let new_entity = views::detail_page::entity_of_album(&new);
        let carried = if moved {
            s.media.rekey_custom(old_entity, new_entity)
        } else {
            s.media.copy_custom(old_entity, new_entity)
        };
        tracing::debug!(
            carried,
            moved,
            "carried a custom album cover after organizing"
        );
    }
}

/// Switch the library's sort order, re-fetches the current library's views in
/// the chosen baked axis. Track ids are stable across axes (only the display +
/// play-context order changes), so playback is undisturbed.
pub(crate) fn set_sort(s: &mut State, axis: BrowseAxis) {
    s.sort_axis = axis;
    s.loudness_sort = None;
    s.library = s.host.views_by(axis);
}

/// Which loudness metric the client-side library sort keys on. Unlike the baked
/// `BrowseAxis` sorts, loudness is joined from the live cache (not a baked axis), so
/// these re-order the current `Vec<TrackView>` in memory over the active base axis.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum LoudnessKey {
    /// Dynamic-range indicator (crest factor), highest (most dynamic) first.
    Dr,
    /// Integrated loudness (LUFS), highest (loudest) first.
    Loudness,
}

/// Stable in-place sort of `library` by a loudness metric, descending (highest value
/// first). Un-analyzed tracks (no loudness, or a non-finite reading) keep their relative
/// order and sort last, so the list stays stable while the background sweep fills values
/// in.
pub(crate) fn sort_by_loudness(library: &mut [TrackView], key: LoudnessKey) {
    use std::cmp::Ordering;
    // `sort_by` is stable, so the (None, None) == Equal arm leaves un-analyzed tracks in
    // their original order at the tail, and analyzed ties keep the base axis order.
    library.sort_by(|a, b| {
        match (loudness_metric(a, key), loudness_metric(b, key)) {
            (Some(x), Some(y)) => y.partial_cmp(&x).unwrap_or(Ordering::Equal), // descending
            (Some(_), None) => Ordering::Less, // analyzed before un-analyzed
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        }
    });
}

/// The sortable loudness value for a track, or `None` when the track is un-analyzed or the
/// reading is non-finite (both sort last).
pub(crate) fn loudness_metric(t: &TrackView, key: LoudnessKey) -> Option<f32> {
    let l = t.loudness.as_ref()?;
    let v = match key {
        LoudnessKey::Dr => l.dr,
        LoudnessKey::Loudness => l.integrated_lufs,
    };
    v.is_finite().then_some(v)
}

/// Pick the library's loudness sort: re-fetch the current base axis, then stable-sort it
/// by `key` (un-analyzed last). Re-applied on each refresh (see the `loudness_dirty` tick)
/// so values slot into place as analysis lands.
pub(crate) fn set_loudness_sort(s: &mut State, key: LoudnessKey) {
    s.loudness_sort = Some(key);
    s.library = s.host.views_by(s.sort_axis);
    sort_by_loudness(&mut s.library, key);
}

/// Re-apply the user's active sort (`sort_axis` + any `loudness_sort`) over a
/// just-refreshed `s.library`, which arrives in the default baked (Artist-Album-Track)
/// order. Keeps the Tracks order matching the highlighted sort pill after a refresh
/// that did NOT come through [`set_sort`] / [`set_loudness_sort`]: the filesystem
/// watcher and Sources edits (via [`apply_watch`]) and the remote connect / disconnect
/// / reconnect / enable paths, which all re-fetch the host's default-order views. A
/// no-op (no host round-trip) in the default-axis, no-loudness-sort case, the common
/// one, so an ordinary rescan stays cheap. Precondition: `s.library` is in default
/// order on entry (as every one of those refreshes leaves it).
///
/// Also the ONE place `media.rebind_library` is called (Task 8): every path that
/// swaps `host`'s underlying `Arc<Library>` lands here EXACTLY once before returning to
/// the view (`apply_watch`'s callers above; the 8 remote connect/disconnect/toggle/
/// reconnect paths in `main.rs`, none of which broadcast a `WatchUpdate`; a ghost relink
/// (`relink_ghost`) DOES broadcast one, so it also funnels through `apply_watch` here).
/// `PlayerHandle::open_folder` is the one swap site this does NOT cover, it is
/// unreachable from the running app (test-only; production always goes through
/// `set_sources`/`rescan_sources`/the remote ops). Rebinding here, unconditionally
/// (not inside either `if`), re-fetches `host.core_library()`'s fresh `Arc` and clears
/// the wrapper's own id-keyed caches, so a cover never resolves against a stale bake
/// after a rescan renumbered ids. Order matters: `s.library`/`s.sources` are already
/// refreshed by every caller before this runs, so `host.core_library()` always reflects
/// the swap that just happened.
///
/// `streaming` marks a streaming-scan partial (append-only): it keeps the durable
/// cover textures rather than clearing them all, so on-screen covers don't flicker on
/// every partial (player#534); the terminal `apply_watch` at scan end passes
/// `streaming = false` for the authoritative clear.
///
/// `settled` marks whether this call is the library's final, settled state for this
/// change, as opposed to a streaming scan partial that will be followed by more
/// partials and then a terminal update. Only a settled call re-rolls the Home page's
/// picks (see below); `apply_partial` is the one caller that passes `settled = false`
/// (and `streaming = true`), every other caller (the terminal `apply_watch`, and the
/// remote connect/disconnect/toggle/reconnect paths) passes `settled = true` (and
/// `streaming = false`). Without this, a streaming rescan would reshuffle Home's picks
/// on every partial instead of once when the scan finishes.
pub(crate) fn reapply_sort(s: &mut State, streaming: bool, settled: bool) {
    if s.sort_axis != BrowseAxis::ArtistAlbumTrack {
        s.library = s.host.views_by(s.sort_axis);
    }
    if let Some(key) = s.loudness_sort {
        sort_by_loudness(&mut s.library, key);
    }
    // A streaming-scan partial (append-only) keeps the durable cover textures rather than
    // clearing them all, so on-screen covers don't flicker on every partial (player#534);
    // the final `apply_watch` at scan end passes `streaming = false` for the authoritative clear.
    if streaming {
        s.media.rebind_library_streaming(&s.host);
    } else {
        s.media.rebind_library(&s.host);
    }
    if settled {
        // Every settled caller has just refreshed `s.library` from the host (this is
        // the one place that happens), so this is also the single choke point for a
        // SETTLED library change: re-roll the Home page's picks once per change, so a
        // finished rescan (or a Sources edit / remote connect-disconnect-reconnect)
        // shows a fresh selection instead of the same one forever. A streaming
        // partial (`settled: false`) skips this, so Home's picks don't reshuffle on
        // every partial while a scan is still in progress.
        s.home_seed = s.home_seed.wrapping_add(crate::views::home::HOME_SEED_STEP);
    }
}

/// Set the output volume (0..1): clamp, update `State::volume` optimistically so
/// the UI (slider + %) tracks immediately, and tell the host. Optimistic because
/// scroll/keyboard nudges are incremental, the next one must read this new value,
/// not wait for the host's echo. Shared by the volume slider, the Up/Down keys,
/// and the scroll-over-volume gesture.
pub(crate) fn set_volume(s: &mut State, v: f32) {
    let v = v.clamp(0.0, 1.0);
    s.volume = v;
    // Raising the volume unmutes (the backend's `VolumeState` clears mute on a
    // positive level); reflect that optimistically so the speaker icon flips
    // without waiting for the next `Tick`.
    if v > 0.0 {
        s.muted = false;
    }
    s.host.send(Command::SetVolume(v));
}

/// Toggle mute (the volume icon). The backend owns the mute state and the
/// pre-mute level (`VolumeState`, #105), so this just dispatches `ToggleMute`
/// and the UI reflects `Tick.muted`.
pub(crate) fn toggle_mute(s: &mut State) {
    s.host.send(Command::ToggleMute);
}

/// How close playback must get to a committed seek target (seconds) before the
/// seek bar stops previewing it and follows real playback again.
pub(crate) const SEEK_SETTLE_SECS: f64 = 0.5;

/// The scrub preview to keep for the next frame, given the committed target
/// (`scrub`), whether the seek bar is still being dragged, and the latest
/// playback `position`. While dragging, the preview is the live drag position and
/// is always kept. Once the user lets go, the target is held until playback lands
/// within [`SEEK_SETTLE_SECS`] of it, so the knob doesn't flick to the stale
/// position and back while the seek is in flight. Pure, so it's unit-tested
/// without a backend.
pub(crate) fn settle_scrub(scrub: Option<f64>, still_dragging: bool, position: f64) -> Option<f64> {
    match scrub {
        Some(target) if !still_dragging && (position - target).abs() < SEEK_SETTLE_SECS => None,
        other => other,
    }
}
