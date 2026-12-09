//! A bottom-right stack of dismissable notification cards (toasts): the universal surface
//! for low-priority, actionable messages (minimized-to-tray, an available update, and
//! future ones). The stack is DERIVED from `State` by [`active_toasts`] each frame, so any
//! subsystem raises a toast simply by reflecting its condition in state; each card carries
//! a ✕ dismiss plus optional action buttons. Mounted in [`crate::view`]'s overlay layer,
//! pinned to the corner and sized to its content, so it never blocks the UI beneath it.
#![forbid(unsafe_code)]

use rune::{Cursor, El, col, el, icon, row, text};

use crate::theme::Palette;
use crate::ui::{Viewport, fx, radius, space, type_};
use crate::updater::UpdateStatus;
use crate::views::icons;
use crate::{PlaybackNotice, State};

/// A stable identity per toast kind, for keying, dismissal routing, and dedup.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ToastId {
    /// "Soul Player is still running in the tray" after a first hide-to-tray.
    TrayMinimized,
    /// An update is downloaded/available and can be installed.
    Update,
    /// The last track-start failed (unreadable/corrupt file, or a format this build
    /// can't decode); raised from [`crate::State::playback_notice`].
    PlaybackFailed,
}

impl ToastId {
    fn card_key(self) -> &'static str {
        match self {
            ToastId::TrayMinimized => "toast-tray",
            ToastId::Update => "toast-update",
            ToastId::PlaybackFailed => "toast-playback",
        }
    }
    fn dismiss_key(self) -> &'static str {
        match self {
            ToastId::TrayMinimized => "toast-tray-dismiss",
            ToastId::Update => "toast-update-dismiss",
            ToastId::PlaybackFailed => "toast-playback-dismiss",
        }
    }
}

/// An extra action button on a toast, besides the ✕ dismiss. `run` applies the effect; the
/// card dismisses the toast afterwards.
struct Action {
    key: &'static str,
    label: String,
    run: fn(&mut State),
    /// A filled, primary-coloured button (the main call to action) vs a quiet one.
    primary: bool,
}

/// One notification card.
struct Toast {
    id: ToastId,
    icon: &'static rune::Icon,
    title: String,
    body: Option<String>,
    actions: Vec<Action>,
}

/// Whether the updater is mid-operation (so its toast shows no "install" button yet).
fn update_busy(status: &UpdateStatus) -> bool {
    matches!(
        status,
        UpdateStatus::Checking | UpdateStatus::Downloading(_) | UpdateStatus::Restarting(_)
    )
}

/// The toasts to show right now, derived from state (top-to-bottom = newest concern last).
/// Pure, so the set is unit-testable without rendering.
fn active_toasts(s: &State) -> Vec<Toast> {
    let mut out = Vec::new();

    // The last track-start failed (unreadable/corrupt file, or a format this build can't
    // decode): surfaced as a toast so a play attempt that produced silence says why,
    // instead of a banner pinned over the page. Cleared when a track actually plays.
    if let Some(notice) = s.playback_notice {
        out.push(Toast {
            id: ToastId::PlaybackFailed,
            icon: &icons::VOLUME_X,
            title: match notice {
                PlaybackNotice::Unsupported => t!("playback.cantPlayUnsupported").to_string(),
                PlaybackNotice::Failed => t!("playback.cantPlay").to_string(),
            },
            body: None,
            actions: Vec::new(),
        });
    }

    // Minimized to tray: armed on the first hide-to-tray (`tray_hint_pending`), shown once.
    if s.tray_hint_pending {
        out.push(Toast {
            id: ToastId::TrayMinimized,
            icon: &icons::INFO,
            title: t!("toast.trayTitle").to_string(),
            body: Some(t!("toast.trayBody").to_string()),
            actions: vec![Action {
                key: "toast-tray-off",
                label: t!("toast.trayTurnOff").to_string(),
                run: turn_off_close_to_tray,
                primary: false,
            }],
        });
    }

    // An available / downloaded update: actionable (not mid-check/download/restart) and not
    // already dismissed for THIS version (a newer one re-raises the toast).
    if let Some(found) = s.update.status.found()
        && !update_busy(&s.update.status)
        && s.update_toast_dismissed.as_deref() != Some(found.version.as_str())
    {
        let label = if found.switch_to_native {
            t!("settings.switchToNative")
        } else {
            t!("settings.installRestart")
        };
        out.push(Toast {
            id: ToastId::Update,
            icon: &icons::DOWNLOAD,
            title: t!("toast.updateTitle").to_string(),
            body: Some(t!("toast.updateBody", version => found.version.clone()).to_string()),
            actions: vec![Action {
                key: "toast-update-install",
                label: label.to_string(),
                run: crate::updater::install_now,
                primary: true,
            }],
        });
    }

    out
}

/// Disable the minimize-to-tray preference, the "Turn off" action on its toast.
fn turn_off_close_to_tray(s: &mut State) {
    crate::set_minimize_to_tray(s, false);
}

/// Dismiss a toast: clear the condition that raised it (so it does not re-appear until the
/// condition recurs). The ✕, and the tail of any action, both route here.
pub(crate) fn dismiss(s: &mut State, id: ToastId) {
    match id {
        // Clears `tray_hint_pending` and persists "seen" so the hint never returns.
        ToastId::TrayMinimized => crate::dismiss_tray_hint(s),
        // Suppress THIS version's toast; a newer version (different string) raises it again.
        ToastId::Update => {
            s.update_toast_dismissed = s.update.status.found().map(|f| f.version.clone());
        }
        // Clear the notice so the failed-playback toast does not return until the next
        // failed track-start (a successful play also clears it, in the Tick handler).
        ToastId::PlaybackFailed => s.playback_notice = None,
    }
}

/// The bottom-right notification stack, or `None` when there are no toasts. `vp` bounds the
/// card width so a card never overflows a narrow (phone) window.
pub(crate) fn overlay(s: &State, p: &Palette, vp: Viewport) -> Option<El> {
    let toasts = active_toasts(s);
    if toasts.is_empty() {
        return None;
    }
    // Up to 360, but never wider than the window minus its margins (phone widths).
    let card_w = (vp.width - 2.0 * space::LG).clamp(220.0, 360.0);
    let cards = toasts.into_iter().map(|t| card(t, card_w, p));
    Some(
        col()
            .key("toast-stack")
            // Pinned to the bottom-right of the window, sized to its content, so empty space
            // around it stays click-through (no fill, no handler = no hit target).
            .pin(None, None, Some(space::LG), Some(space::LG))
            .gap(space::SM)
            .items_end()
            .children(cards),
    )
}

/// One card: an icon + title + ✕ on the first row, an optional body, then any action buttons.
fn card(t: Toast, width: f32, p: &Palette) -> El {
    let id = t.id;
    let dismiss_btn = el()
        .key(id.dismiss_key())
        .role("button")
        .label(t!("playback.dismiss").to_string())
        .focusable(true)
        .padding(space::XS)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .hover(p.fg.alpha(fx::HOVER))
        .on_press(move |s: &mut State| dismiss(s, id))
        .child(text("\u{2715}".to_string()).color(p.text_secondary));

    let header = row()
        .gap(space::SM)
        .center_y()
        .child(icon(t.icon, 18.0).color(p.fg))
        .child(
            text(t.title)
                .font(type_::ITEM)
                .color(p.fg)
                .grow(1.0)
                .min_w(0.0)
                .wrap(),
        )
        .child(dismiss_btn);

    let mut c = col()
        .key(id.card_key())
        .w(width)
        .fill(p.card)
        .border(1.0, p.border)
        .radius(radius::LG)
        .padding(space::MD)
        .gap(space::SM)
        .child(header);

    if let Some(body) = t.body {
        c = c.child(
            text(body)
                .font(type_::CAPTION)
                .color(p.text_secondary)
                .wrap(),
        );
    }

    if !t.actions.is_empty() {
        let mut actions = row().gap(space::SM).flex_wrap().justify_end();
        for a in t.actions {
            let run = a.run;
            let (fill, fg, border) = if a.primary {
                (p.primary, p.bg, 0.0)
            } else {
                (p.bg, p.fg, 1.0)
            };
            actions = actions.child(
                el().key(a.key)
                    .role("button")
                    .label(a.label.clone())
                    .focusable(true)
                    .px(space::MD)
                    .py(space::SM)
                    .radius(radius::SM)
                    .fill(fill)
                    .border(border, p.border)
                    .center()
                    .cursor(Cursor::Pointer)
                    .child(text(a.label).color(fg))
                    .on_press(move |s: &mut State| {
                        run(s);
                        dismiss(s, id);
                    }),
            );
        }
        c = c.child(actions);
    }

    c
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(s: &State) -> Vec<ToastId> {
        active_toasts(s).into_iter().map(|t| t.id).collect()
    }

    #[test]
    fn the_tray_toast_is_active_only_while_the_hint_is_pending() {
        let mut s = State::new(soul_player_host::PlayerHandle::recording());
        assert!(ids(&s).is_empty(), "nothing by default");
        s.tray_hint_pending = true;
        assert_eq!(ids(&s), vec![ToastId::TrayMinimized]);
    }

    #[test]
    fn the_update_toast_follows_the_status_and_per_version_dismissal() {
        use crate::update::Found;
        let mut s = State::new(soul_player_host::PlayerHandle::recording());
        let found = Found {
            version: "9.9.9".into(),
            notes: None,
            switch_to_native: false,
        };
        // No update -> no toast.
        assert!(!ids(&s).contains(&ToastId::Update));
        // Available -> toast.
        s.update.status = UpdateStatus::Available(found.clone());
        assert!(ids(&s).contains(&ToastId::Update));
        // Mid-download -> suppressed (no install button yet).
        s.update.status = UpdateStatus::Downloading(found.clone());
        assert!(!ids(&s).contains(&ToastId::Update));
        // Ready -> toast again.
        s.update.status = UpdateStatus::Ready(found);
        assert!(ids(&s).contains(&ToastId::Update));
        // Dismissing this version suppresses it...
        dismiss(&mut s, ToastId::Update);
        assert!(!ids(&s).contains(&ToastId::Update));
        // ...but a newer version raises it again.
        s.update.status = UpdateStatus::Ready(Found {
            version: "9.9.10".into(),
            notes: None,
            switch_to_native: false,
        });
        assert!(ids(&s).contains(&ToastId::Update));
    }

    #[test]
    fn the_playback_toast_follows_the_notice_and_dismissal() {
        let mut s = State::new(soul_player_host::PlayerHandle::recording());
        assert!(
            !ids(&s).contains(&ToastId::PlaybackFailed),
            "none by default"
        );
        s.playback_notice = Some(PlaybackNotice::Failed);
        assert!(ids(&s).contains(&ToastId::PlaybackFailed));
        // The dismiss clears the notice, so the toast does not re-appear.
        dismiss(&mut s, ToastId::PlaybackFailed);
        assert_eq!(s.playback_notice, None);
        assert!(!ids(&s).contains(&ToastId::PlaybackFailed));
    }
}
