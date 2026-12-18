//! The **rebindable keyboard-shortcut table**. One source of truth for the in-window
//! shortcuts: a [`ShortcutAction`] per command, each mapped to one or more `rune::Chord`s
//! that default to the advertised bindings and can be overridden by the user (persisted in
//! `config.toml`). `handle_key` dispatches through [`Shortcuts::action_for`], and the
//! Settings -> Keyboard pane edits the same table, so what the pane shows is exactly what
//! fires. Built on rune's `Chord` model (parse / match / canonical `Display` / conflict
//! `same_keys` / per-platform `label`), so bindings follow the platform (Ctrl vs the primary
//! modifier) and round-trip through the config file cleanly.
//!
//! An action can carry SEVERAL chords (for example Back is Escape and Backspace); any one of
//! them fires it, and the Keyboard pane can add or drop individual chords.
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, HashMap};

use rune::{Chord, ChordKey, ChordMod, Key, KeyEvent, KeyPlatform};

/// An in-window action a key chord can trigger. Ordered as the Settings pane lists them.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
pub(crate) enum ShortcutAction {
    PlayPause,
    Next,
    Prev,
    VolumeUp,
    VolumeDown,
    Mute,
    Shuffle,
    RepeatCycle,
    /// Scroll the active list/grid fully to the top / bottom (Ctrl+Home / Ctrl+End).
    ScrollTop,
    ScrollBottom,
    /// Nudge the lyrics sync offset earlier / later, or reset it. These act only on the
    /// lyrics page (see `dispatch_shortcut`); registered here so they are rebindable and
    /// show in Settings -> Keyboard like every other binding.
    LyricsSyncEarlier,
    LyricsSyncLater,
    LyricsSyncReset,
    /// Step back to the previous view (`crate::go_back`). Bound to BOTH Escape and Backspace
    /// by default, the first multi-chord action; a focused text field consumes Backspace for
    /// editing before `handle_key` sees it, and Escape first closes any open overlay, so Back
    /// only fires when neither applies.
    Back,
    /// Undo / redo the pending edits in the Fix-Tags Metadata Manager. These act only
    /// while the Manager is open (see `dispatch_shortcut`); a focused cell editor
    /// consumes the key for its own text undo first, so they step the Manager's edit
    /// history only when not typing.
    ManagerUndo,
    ManagerRedo,
}

/// A grouping of shortcuts in the Settings -> Keyboard pane, so related bindings sit
/// under one heading.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ShortcutCategory {
    Playback,
    Navigation,
    Lyrics,
    Manager,
}

impl ShortcutCategory {
    /// The i18n key for this category's section heading.
    pub(crate) fn label_key(self) -> &'static str {
        match self {
            Self::Playback => "settings.kbdSectionPlayback",
            Self::Navigation => "settings.kbdSectionNavigation",
            Self::Lyrics => "settings.kbdSectionLyrics",
            Self::Manager => "settings.kbdSectionManager",
        }
    }
}

impl ShortcutAction {
    /// Every action, in display order.
    pub(crate) const ALL: [ShortcutAction; 16] = [
        Self::PlayPause,
        Self::Next,
        Self::Prev,
        Self::VolumeUp,
        Self::VolumeDown,
        Self::Mute,
        Self::Shuffle,
        Self::RepeatCycle,
        Self::ScrollTop,
        Self::ScrollBottom,
        Self::Back,
        Self::LyricsSyncEarlier,
        Self::LyricsSyncLater,
        Self::LyricsSyncReset,
        Self::ManagerUndo,
        Self::ManagerRedo,
    ];

    /// The Settings-pane section this action groups under.
    pub(crate) fn category(self) -> ShortcutCategory {
        use ShortcutCategory as C;
        match self {
            Self::PlayPause
            | Self::Next
            | Self::Prev
            | Self::VolumeUp
            | Self::VolumeDown
            | Self::Mute
            | Self::Shuffle
            | Self::RepeatCycle => C::Playback,
            Self::ScrollTop | Self::ScrollBottom | Self::Back => C::Navigation,
            Self::LyricsSyncEarlier | Self::LyricsSyncLater | Self::LyricsSyncReset => C::Lyrics,
            Self::ManagerUndo | Self::ManagerRedo => C::Manager,
        }
    }

    /// The stable id used as this action's key in the config file. Never change these, old
    /// configs key off them.
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::PlayPause => "play-pause",
            Self::Next => "next",
            Self::Prev => "prev",
            Self::VolumeUp => "vol-up",
            Self::VolumeDown => "vol-down",
            Self::Mute => "mute",
            Self::Shuffle => "shuffle",
            Self::RepeatCycle => "repeat",
            Self::ScrollTop => "scroll-top",
            Self::ScrollBottom => "scroll-bottom",
            Self::LyricsSyncEarlier => "lyrics-sync-earlier",
            Self::LyricsSyncLater => "lyrics-sync-later",
            Self::LyricsSyncReset => "lyrics-sync-reset",
            Self::Back => "back",
            Self::ManagerUndo => "manager-undo",
            Self::ManagerRedo => "manager-redo",
        }
    }

    /// The i18n key for this action's human label.
    pub(crate) fn label_key(self) -> &'static str {
        match self {
            Self::PlayPause => "settings.kbdPlayPause",
            Self::Next => "settings.kbdNext",
            Self::Prev => "settings.kbdPrev",
            Self::VolumeUp => "settings.kbdVolUp",
            Self::VolumeDown => "settings.kbdVolDown",
            Self::Mute => "settings.kbdMute",
            Self::Shuffle => "settings.kbdShuffle",
            Self::RepeatCycle => "settings.kbdRepeat",
            Self::ScrollTop => "settings.kbdScrollTop",
            Self::ScrollBottom => "settings.kbdScrollBottom",
            Self::LyricsSyncEarlier => "settings.kbdLyricsEarlier",
            Self::LyricsSyncLater => "settings.kbdLyricsLater",
            Self::LyricsSyncReset => "settings.kbdLyricsReset",
            Self::Back => "settings.kbdBack",
            Self::ManagerUndo => "settings.kbdManagerUndo",
            Self::ManagerRedo => "settings.kbdManagerRedo",
        }
    }

    /// The default chord strings (rune's accelerator grammar), the binding(s) shipped out of
    /// the box and what "reset" restores. Most actions have one; Back has two.
    pub(crate) fn default_chords(self) -> &'static [&'static str] {
        match self {
            Self::PlayPause => &["ctrl+space"],
            Self::Next => &["ctrl+right"],
            Self::Prev => &["ctrl+left"],
            Self::VolumeUp => &["ctrl+up"],
            Self::VolumeDown => &["ctrl+down"],
            Self::Mute => &["ctrl+m"],
            Self::Shuffle => &["s"],
            Self::RepeatCycle => &["r"],
            Self::ScrollTop => &["ctrl+home"],
            Self::ScrollBottom => &["ctrl+end"],
            Self::LyricsSyncEarlier => &["="],
            Self::LyricsSyncLater => &["-"],
            Self::LyricsSyncReset => &["0"],
            Self::Back => &["escape", "backspace"],
            Self::ManagerUndo => &["ctrl+z"],
            // One default chord (a second would make two wide pills overflow the
            // narrow Settings row at the longest locale); Ctrl+Y can be ADDED there.
            Self::ManagerRedo => &["ctrl+shift+z"],
        }
    }

    fn default_parsed(self) -> Vec<Chord> {
        self.default_chords()
            .iter()
            .map(|s| Chord::parse(s).expect("a default chord string always parses"))
            .collect()
    }
}

/// The live keybinding table: every action's defaults with the user's overrides applied.
/// Each action keeps at least one chord (see [`Shortcuts::remove`]).
#[derive(Clone)]
pub(crate) struct Shortcuts {
    binds: BTreeMap<ShortcutAction, Vec<Chord>>,
}

impl Shortcuts {
    /// Build from persisted overrides (`action-id -> chord string`, one or more chords joined
    /// by `, `). An unknown id, an unparseable chord, or an override that yields no usable
    /// chord falls back to the default, so a stale or hand-edited config never leaves an
    /// action unbound.
    pub(crate) fn from_overrides(overrides: &HashMap<String, String>) -> Self {
        let binds = ShortcutAction::ALL
            .into_iter()
            .map(|a| {
                let chords = overrides
                    .get(a.id())
                    .map(|s| {
                        s.split(',')
                            .filter_map(|part| Chord::parse(part.trim()).ok())
                            .collect::<Vec<_>>()
                    })
                    .filter(|parsed| !parsed.is_empty())
                    .unwrap_or_else(|| a.default_parsed());
                (a, chords)
            })
            .collect();
        Self { binds }
    }

    /// The chords currently bound to `a` (at least one).
    pub(crate) fn chords(&self, a: ShortcutAction) -> &[Chord] {
        &self.binds[&a]
    }

    /// The action `ev` triggers, resolving chords with `platform`'s conventions (pass the
    /// running platform in the app; a fixed one in tests). Any one of an action's chords fires
    /// it.
    pub(crate) fn action_for_on(
        &self,
        ev: &KeyEvent,
        platform: KeyPlatform,
    ) -> Option<ShortcutAction> {
        ShortcutAction::ALL
            .into_iter()
            .find(|a| self.binds[a].iter().any(|c| c.matches_on(ev, platform)))
    }

    /// The action `ev` triggers on the running platform.
    pub(crate) fn action_for(&self, ev: &KeyEvent) -> Option<ShortcutAction> {
        self.action_for_on(ev, KeyPlatform::current())
    }

    /// The action already bound to the same keys as `chord` (other than `except`), for a
    /// conflict warning while rebinding. `None` when `chord` is free. Checks every chord of
    /// every other action.
    pub(crate) fn conflict(
        &self,
        chord: &Chord,
        except: ShortcutAction,
        platform: KeyPlatform,
    ) -> Option<ShortcutAction> {
        ShortcutAction::ALL
            .into_iter()
            .find(|&a| a != except && self.binds[&a].iter().any(|c| c.same_keys(chord, platform)))
    }

    /// Rebind `a` to exactly `chord`, replacing any existing chords. A test-only helper for the
    /// replace case; production code appends chords via [`Shortcuts::add`] and drops them via
    /// [`Shortcuts::remove`].
    #[cfg(test)]
    pub(crate) fn set(&mut self, a: ShortcutAction, chord: Chord) {
        self.binds.insert(a, vec![chord]);
    }

    /// Append `chord` to `a`'s bindings, unless an existing chord already resolves to the same
    /// keys (dedup), so capturing a key the action already has is a no-op.
    pub(crate) fn add(&mut self, a: ShortcutAction, chord: Chord) {
        let platform = KeyPlatform::current();
        let binds = self.binds.entry(a).or_default();
        if !binds.iter().any(|c| c.same_keys(&chord, platform)) {
            binds.push(chord);
        }
    }

    /// Drop the chord matching `chord` from `a`, but only while more than one remains: an
    /// action never becomes unbound. A no-op when `a` has a single chord or none match.
    pub(crate) fn remove(&mut self, a: ShortcutAction, chord: Chord) {
        let platform = KeyPlatform::current();
        let binds = self.binds.entry(a).or_default();
        if binds.len() > 1
            && let Some(i) = binds.iter().position(|c| c.same_keys(&chord, platform))
        {
            binds.remove(i);
        }
    }

    /// Restore `a` to its default binding(s).
    pub(crate) fn reset(&mut self, a: ShortcutAction) {
        self.binds.insert(a, a.default_parsed());
    }

    /// Restore every action to its defaults.
    pub(crate) fn reset_all(&mut self) {
        for a in ShortcutAction::ALL {
            self.reset(a);
        }
    }

    /// Whether `a` is still bound to exactly its defaults.
    pub(crate) fn is_default(&self, a: ShortcutAction) -> bool {
        self.binds[&a] == a.default_parsed()
    }

    /// Whether every action is bound to its default (so "reset all" is a no-op).
    pub(crate) fn all_default(&self) -> bool {
        ShortcutAction::ALL.into_iter().all(|a| self.is_default(a))
    }

    /// Only the non-default bindings as `id -> canonical chord string(s)` (several chords
    /// joined by `, `), so the config stores the user's changes, not a frozen copy of the
    /// defaults (new defaults then take effect). Every action keeps at least one chord, so a
    /// stored value is never empty.
    pub(crate) fn overrides(&self) -> HashMap<String, String> {
        ShortcutAction::ALL
            .into_iter()
            .filter(|&a| !self.is_default(a))
            .map(|a| {
                let joined = self.binds[&a]
                    .iter()
                    .map(|c| c.to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                (a.id().to_string(), joined)
            })
            .collect()
    }
}

impl Default for Shortcuts {
    fn default() -> Self {
        Self::from_overrides(&HashMap::new())
    }
}

/// Build a [`Chord`] from a captured key press, for the rebind "press a key" flow. Returns
/// `None` for a press that can't be a shortcut on its own, a bare modifier, Escape (the
/// caller treats it as cancel), or an unmapped key.
pub(crate) fn event_to_chord(ev: &KeyEvent) -> Option<Chord> {
    let key = match &ev.key {
        Key::Text(t) => ChordKey::Char(t.chars().next()?),
        Key::Command(c) => ChordKey::Char(*c),
        Key::Left => ChordKey::Left,
        Key::Right => ChordKey::Right,
        Key::Up => ChordKey::Up,
        Key::Down => ChordKey::Down,
        Key::Enter => ChordKey::Enter,
        Key::Tab => ChordKey::Tab,
        Key::Backspace => ChordKey::Backspace,
        Key::Delete => ChordKey::Delete,
        Key::Insert => ChordKey::Insert,
        Key::Home => ChordKey::Home,
        Key::End => ChordKey::End,
        Key::PageUp => ChordKey::PageUp,
        Key::PageDown => ChordKey::PageDown,
        Key::Function(n) => ChordKey::Function(*n),
        Key::ContextMenu => ChordKey::ContextMenu,
        // Escape = cancel (handled upstream); bare modifiers and anything else are not chords.
        _ => return None,
    };
    let mut chord = Chord::new(key);
    // `ctrl` is the physical Control key; the primary modifier without it is macOS's Cmd.
    if ev.mods.ctrl {
        chord = chord.with(ChordMod::Ctrl);
    } else if ev.mods.cmd {
        chord = chord.with(ChordMod::Primary);
    }
    if ev.mods.alt {
        chord = chord.with(ChordMod::Alt);
    }
    if ev.mods.shift {
        chord = chord.with(ChordMod::Shift);
    }
    if ev.mods.logo {
        chord = chord.with(ChordMod::Super);
    }
    Some(chord)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Key, Mods};

    // A fixed platform where Ctrl is the primary modifier, so the chord math is deterministic
    // regardless of the host the tests run on.
    const PC: KeyPlatform = KeyPlatform::Windows;

    fn ev(key: Key, mods: Mods) -> KeyEvent {
        KeyEvent { key, mods }
    }
    fn ctrl() -> Mods {
        Mods {
            ctrl: true,
            ..Mods::default()
        }
    }
    fn text(s: &str) -> Key {
        Key::Text(s.to_string())
    }

    #[test]
    fn defaults_bind_the_advertised_chords() {
        let s = Shortcuts::default();
        assert_eq!(
            s.action_for_on(&ev(text(" "), ctrl()), PC),
            Some(ShortcutAction::PlayPause)
        );
        assert_eq!(
            s.action_for_on(&ev(Key::Right, ctrl()), PC),
            Some(ShortcutAction::Next)
        );
        assert_eq!(
            s.action_for_on(&ev(Key::Left, ctrl()), PC),
            Some(ShortcutAction::Prev)
        );
        assert_eq!(
            s.action_for_on(&ev(Key::Up, ctrl()), PC),
            Some(ShortcutAction::VolumeUp)
        );
        assert_eq!(
            s.action_for_on(&ev(Key::Command('m'), ctrl()), PC),
            Some(ShortcutAction::Mute)
        );
        // Bare S / R drive shuffle / repeat.
        assert_eq!(
            s.action_for_on(&ev(text("s"), Mods::default()), PC),
            Some(ShortcutAction::Shuffle)
        );
        // An unbound key triggers nothing.
        assert_eq!(s.action_for_on(&ev(text("q"), Mods::default()), PC), None);
    }

    #[test]
    fn back_binds_escape_and_backspace_by_default() {
        let s = Shortcuts::default();
        // Both of Back's default chords fire it.
        assert_eq!(
            s.action_for_on(&ev(Key::Escape, Mods::default()), PC),
            Some(ShortcutAction::Back)
        );
        assert_eq!(
            s.action_for_on(&ev(Key::Backspace, Mods::default()), PC),
            Some(ShortcutAction::Back)
        );
        assert_eq!(s.chords(ShortcutAction::Back).len(), 2);
    }

    #[test]
    fn an_override_replaces_the_default() {
        let mut ov = HashMap::new();
        ov.insert("play-pause".to_string(), "space".to_string());
        let s = Shortcuts::from_overrides(&ov);
        // Bare Space now plays/pauses, and the old Ctrl+Space no longer does.
        assert_eq!(
            s.action_for_on(&ev(text(" "), Mods::default()), PC),
            Some(ShortcutAction::PlayPause)
        );
        assert_eq!(s.action_for_on(&ev(text(" "), ctrl()), PC), None);
    }

    #[test]
    fn a_multi_chord_override_round_trips() {
        // An action can carry several chords, joined by `, ` in the config.
        let mut ov = HashMap::new();
        ov.insert("play-pause".to_string(), "space, ctrl+p".to_string());
        let s = Shortcuts::from_overrides(&ov);
        assert_eq!(s.chords(ShortcutAction::PlayPause).len(), 2);
        // Either chord fires the action.
        assert_eq!(
            s.action_for_on(&ev(text(" "), Mods::default()), PC),
            Some(ShortcutAction::PlayPause)
        );
        assert_eq!(
            s.action_for_on(&ev(Key::Command('p'), ctrl()), PC),
            Some(ShortcutAction::PlayPause)
        );
        // It round-trips through overrides()/from_overrides unchanged.
        let ov2 = s.overrides();
        assert_eq!(
            ov2.get("play-pause").map(String::as_str),
            Some("space, ctrl+p")
        );
        let s2 = Shortcuts::from_overrides(&ov2);
        assert_eq!(s2.chords(ShortcutAction::PlayPause).len(), 2);
    }

    #[test]
    fn a_garbled_override_falls_back_to_the_default() {
        let mut ov = HashMap::new();
        ov.insert("play-pause".to_string(), "not a chord!!".to_string());
        let s = Shortcuts::from_overrides(&ov);
        assert_eq!(
            s.action_for_on(&ev(text(" "), ctrl()), PC),
            Some(ShortcutAction::PlayPause)
        );
    }

    #[test]
    fn add_dedups_and_remove_keeps_at_least_one() {
        let mut s = Shortcuts::default();
        let esc = Chord::parse("escape").unwrap();
        let bsp = Chord::parse("backspace").unwrap();
        // Back ships with both chords.
        assert_eq!(s.chords(ShortcutAction::Back).len(), 2);
        // Adding a chord the action already has is a no-op (dedup).
        s.add(ShortcutAction::Back, esc);
        assert_eq!(s.chords(ShortcutAction::Back).len(), 2);
        // Removing one leaves the other.
        s.remove(ShortcutAction::Back, bsp);
        assert_eq!(s.chords(ShortcutAction::Back).len(), 1);
        // Removing the last is refused: an action never becomes unbound.
        s.remove(ShortcutAction::Back, esc);
        assert_eq!(s.chords(ShortcutAction::Back).len(), 1);
    }

    #[test]
    fn conflict_detects_a_chord_already_bound_elsewhere() {
        let s = Shortcuts::default();
        // Ctrl+Left is Prev; trying to assign it to Next flags the conflict.
        let prev_chord = Chord::parse("ctrl+left").unwrap();
        assert_eq!(
            s.conflict(&prev_chord, ShortcutAction::Next, PC),
            Some(ShortcutAction::Prev)
        );
        // Re-assigning an action its own current chord is not a conflict.
        assert_eq!(s.conflict(&prev_chord, ShortcutAction::Prev, PC), None);
        // Backspace is one of Back's chords, so it reports Back as the owner.
        let bsp = Chord::parse("backspace").unwrap();
        assert_eq!(
            s.conflict(&bsp, ShortcutAction::Next, PC),
            Some(ShortcutAction::Back)
        );
        // A free chord has no conflict.
        let free = Chord::parse("ctrl+j").unwrap();
        assert_eq!(s.conflict(&free, ShortcutAction::Next, PC), None);
    }

    #[test]
    fn event_to_chord_captures_a_press() {
        // Ctrl+M as the window delivers it (Command char + ctrl mod).
        let chord = event_to_chord(&ev(Key::Command('m'), ctrl())).unwrap();
        assert!(chord.matches_on(&ev(Key::Command('m'), ctrl()), PC));
        assert_eq!(chord.to_string(), "ctrl+m");
        // A bare arrow.
        let right = event_to_chord(&ev(Key::Right, Mods::default())).unwrap();
        assert_eq!(right.to_string(), "right");
        // Escape is not a bindable chord (the editor treats it as cancel).
        assert!(event_to_chord(&ev(Key::Escape, Mods::default())).is_none());
    }

    #[test]
    fn overrides_round_trip_only_the_changes() {
        let mut s = Shortcuts::default();
        assert!(s.overrides().is_empty(), "a fresh table persists nothing");
        s.set(ShortcutAction::PlayPause, Chord::parse("space").unwrap());
        let ov = s.overrides();
        assert_eq!(ov.len(), 1);
        assert_eq!(ov.get("play-pause").map(String::as_str), Some("space"));
        // Rebuilding from the persisted overrides restores the same behaviour.
        let s2 = Shortcuts::from_overrides(&ov);
        assert_eq!(
            s2.action_for_on(&ev(text(" "), Mods::default()), PC),
            Some(ShortcutAction::PlayPause)
        );
        assert!(!s2.is_default(ShortcutAction::PlayPause));
        assert!(s2.is_default(ShortcutAction::Next));
    }

    #[test]
    fn reset_restores_defaults() {
        let mut s = Shortcuts::default();
        s.set(ShortcutAction::Mute, Chord::parse("ctrl+j").unwrap());
        assert!(!s.all_default());
        s.reset(ShortcutAction::Mute);
        assert!(s.all_default());
        assert_eq!(
            s.action_for_on(&ev(Key::Command('m'), ctrl()), PC),
            Some(ShortcutAction::Mute)
        );
    }

    #[test]
    fn scroll_actions_bind_ctrl_home_and_ctrl_end() {
        let s = Shortcuts::default();
        assert_eq!(
            s.action_for_on(&ev(Key::Home, ctrl()), PC),
            Some(ShortcutAction::ScrollTop)
        );
        assert_eq!(
            s.action_for_on(&ev(Key::End, ctrl()), PC),
            Some(ShortcutAction::ScrollBottom)
        );
        assert_eq!(ShortcutAction::ALL.len(), 16);
        // Stable ids + default chords round-trip through parse.
        assert_eq!(ShortcutAction::ScrollTop.id(), "scroll-top");
        assert_eq!(ShortcutAction::ScrollBottom.id(), "scroll-bottom");
        assert!(
            ShortcutAction::ScrollTop
                .default_chords()
                .iter()
                .all(|c| Chord::parse(c).is_ok())
        );
        assert!(
            ShortcutAction::ScrollBottom
                .default_chords()
                .iter()
                .all(|c| Chord::parse(c).is_ok())
        );
    }
}
