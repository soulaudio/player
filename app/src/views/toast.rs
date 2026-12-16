//! A bottom-right stack of dismissable notification cards (toasts): the universal surface
//! for low-priority, actionable messages (minimized-to-tray, an available update, and
//! future ones). The stack is DERIVED from `State` by [`active_toasts`] each frame, so any
//! subsystem raises a toast simply by reflecting its condition in state; each card carries
//! a ✕ dismiss plus optional action buttons. Mounted in [`crate::view`]'s overlay layer,
//! pinned to the corner and sized to its content, so it never blocks the UI beneath it.
#![forbid(unsafe_code)]

use rune::{Cursor, El, col, el, icon, row, text};

use soul_player_host::SourceKind;

use crate::metadata_manager::ApplyNotice;
use crate::plural::tn;
use crate::theme::Palette;
use crate::ui::{Viewport, fx, radius, space, type_};
use crate::updater::UpdateStatus;
use crate::views::icons;
use crate::views::settings::display_host;
use crate::{PlaybackNotice, State};

/// A stable identity per toast kind, for keying, dismissal routing, and dedup.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum ToastId {
    /// "Soul Audio Player is still running in the tray" after a first hide-to-tray.
    TrayMinimized,
    /// An update is downloaded/available and can be installed.
    Update,
    /// A source (keyed by its `path`/url string) that can't be loaded right now: a
    /// local root gone, or a remote that is probed-and-offline.
    SourceUnavailable(String),
    /// A local root (keyed by its path string) whose newest scan could not be saved.
    SourceSaveFailed(String),
    /// The last track-start failed (unreadable/corrupt file, or a format this build
    /// can't decode); raised from [`crate::State::playback_notice`].
    PlaybackFailed,
    /// The Metadata Manager's last Apply finished (fields written, or a hard
    /// error); raised from `State::metadata_mgr.apply_notice`.
    MetadataApplied,
    /// The library has tracks that need metadata review; a universal, dismissible
    /// nudge with a "Review" action that opens the Manager. Raised whenever the
    /// count is nonzero and not dismissed this session.
    MetadataPending,
}

impl ToastId {
    fn card_key(&self) -> String {
        match self {
            ToastId::TrayMinimized => "toast-tray".to_string(),
            ToastId::Update => "toast-update".to_string(),
            ToastId::SourceUnavailable(k) => format!("toast-source-unavailable-{k}"),
            ToastId::SourceSaveFailed(k) => format!("toast-source-save-failed-{k}"),
            ToastId::PlaybackFailed => "toast-playback".to_string(),
            ToastId::MetadataApplied => "toast-metadata-applied".to_string(),
            ToastId::MetadataPending => "toast-metadata-pending".to_string(),
        }
    }
    fn dismiss_key(&self) -> String {
        match self {
            ToastId::TrayMinimized => "toast-tray-dismiss".to_string(),
            ToastId::Update => "toast-update-dismiss".to_string(),
            ToastId::SourceUnavailable(k) => format!("toast-source-unavailable-dismiss-{k}"),
            ToastId::SourceSaveFailed(k) => format!("toast-source-save-failed-dismiss-{k}"),
            ToastId::PlaybackFailed => "toast-playback-dismiss".to_string(),
            ToastId::MetadataApplied => "toast-metadata-applied-dismiss".to_string(),
            ToastId::MetadataPending => "toast-metadata-pending-dismiss".to_string(),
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

    // Sources that can't be loaded right now: a local root gone (unplugged / deleted) or a
    // remote that was probed and is offline. One card each, with a cloud (remote) or folder
    // (local) icon, unless the user has silenced it. A disabled source is intentionally off,
    // not a failure, so it is skipped; a remote not yet probed (no `last_checked`) is still
    // connecting, not failed, so it is skipped too.
    for st in &s.sources {
        if !st.enabled || st.available {
            continue;
        }
        let connecting = matches!(&st.kind, SourceKind::Remote { .. })
            && st
                .remote
                .as_ref()
                .is_none_or(|h| h.last_checked_unix.is_none());
        if connecting {
            continue;
        }
        let key = st.path.to_string_lossy().into_owned();
        if s.source_toast_dismissed.contains(&key) {
            continue;
        }
        let (ic, name): (&'static rune::Icon, String) = match &st.kind {
            SourceKind::Remote { url } => (&icons::CLOUD, display_host(url)),
            SourceKind::Local { path } => (&icons::FOLDER, source_basename(path)),
        };
        out.push(Toast {
            id: ToastId::SourceUnavailable(key),
            icon: ic,
            title: t!("toast.sourceUnavailableTitle", name => name).to_string(),
            body: Some(t!("toast.sourceUnavailableBody").to_string()),
            actions: Vec::new(),
        });
    }

    // The Metadata Manager's last Apply: a success count (with any per-file failures
    // appended) or a hard error. One card, cleared when dismissed (or when the next
    // Apply starts). The in-view result panel keeps the detail; this is the glanceable
    // confirmation that the write happened.
    if let Some(notice) = &s.metadata_mgr.apply_notice {
        let (ic, title, body): (&'static rune::Icon, String, Option<String>) = match notice {
            ApplyNotice::Applied { applied, failed } => (
                &icons::CHECK,
                t!("metadata.toast.appliedTitle", count => *applied).to_string(),
                (*failed > 0)
                    .then(|| t!("metadata.toast.failedBody", count => *failed).to_string()),
            ),
            ApplyNotice::Failed(err) => (
                &icons::INFO,
                t!("metadata.toast.errorTitle").to_string(),
                Some(err.clone()),
            ),
        };
        out.push(Toast {
            id: ToastId::MetadataApplied,
            icon: ic,
            title,
            body,
            actions: Vec::new(),
        });
    }

    // A local root whose newest scan could not be saved to disk: it kept its last saved
    // library, but the user should know the latest changes are not durable yet.
    if let Some(root) = &s.save_failed_notice {
        out.push(Toast {
            id: ToastId::SourceSaveFailed(root.to_string_lossy().into_owned()),
            icon: &icons::FOLDER,
            title: t!("toast.saveFailedTitle").to_string(),
            body: Some(t!("toast.saveFailedBody", name => source_basename(root)).to_string()),
            actions: Vec::new(),
        });
    }

    // Tracks that still need metadata review: a universal nudge (any route, not just
    // the Library banner) with a one-press "Review" that opens the Manager. Held back
    // while a scan is running (the count churns as the library fills, so wait for the
    // final number), while the Manager is already open (you are reviewing), and right
    // after an Apply (the Applied toast above owns that moment); dismissed otherwise.
    if s.scan_progress.is_none()
        && !s.metadata_pending_toast_dismissed
        && !s.metadata_mgr.open
        && s.metadata_mgr.apply_notice.is_none()
    {
        // Count only once the cheap gates pass (memoized, but this also skips it
        // entirely in the common dismissed / scanning / reviewing states).
        let pending = s.needs_review_count();
        if pending > 0 {
            out.push(Toast {
                id: ToastId::MetadataPending,
                icon: &icons::INFO,
                title: tn("library.needsMetadata", pending),
                body: None,
                actions: vec![Action {
                    key: "toast-metadata-review",
                    label: t!("library.reviewMetadata").to_string(),
                    run: crate::open_metadata_manager,
                    primary: true,
                }],
            });
        }
    }

    out
}

/// The last path component of a local root, for a source's display name in a toast
/// (falls back to the whole path when there is no final component).
fn source_basename(p: &std::path::Path) -> String {
    p.file_name().map_or_else(
        || p.to_string_lossy().into_owned(),
        |n| n.to_string_lossy().into_owned(),
    )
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
        // Silence this source until it is available again: `apply_watch` prunes the set to
        // still-unavailable sources, so a recovered-then-failed source re-alerts.
        ToastId::SourceUnavailable(key) => {
            s.source_toast_dismissed.insert(key);
        }
        // Clear the one-shot save-failed notice (the next scan re-raises it if it recurs).
        ToastId::SourceSaveFailed(_) => {
            s.save_failed_notice = None;
        }
        // Clear the notice so the failed-playback toast does not return until the next
        // failed track-start (a successful play also clears it, in the Tick handler).
        ToastId::PlaybackFailed => s.playback_notice = None,
        // Clear the one-shot apply outcome (the in-view result panel keeps the detail).
        ToastId::MetadataApplied => s.metadata_mgr.apply_notice = None,
        // Silence the needs-review nudge for the session (a relaunch re-raises it while
        // the count is still nonzero); the "Review" action routes here after opening.
        ToastId::MetadataPending => s.metadata_pending_toast_dismissed = true,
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
    let dismiss_id = id.clone();
    let dismiss_btn = el()
        .key(id.dismiss_key())
        .role("button")
        .label(t!("playback.dismiss").to_string())
        .focusable(true)
        .padding(space::XS)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        .hover(p.fg.alpha(fx::HOVER))
        .on_press(move |s: &mut State| dismiss(s, dismiss_id.clone()))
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
            let action_id = id.clone();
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
                        dismiss(s, action_id.clone());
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
    fn the_needs_metadata_toast_tracks_the_library_and_its_gates() {
        let mut s = State::new(soul_player_host::PlayerHandle::recording());
        // Empty library -> nothing to review.
        assert!(
            !ids(&s).contains(&ToastId::MetadataPending),
            "no toast with an empty library"
        );
        // A default track has no artist/album, so it needs review -> a toast with a
        // single primary "Review" action.
        s.library = vec![soul_player_host::TrackView::default()];
        let t = active_toasts(&s)
            .into_iter()
            .find(|t| t.id == ToastId::MetadataPending)
            .expect("a track needing metadata raises the toast");
        assert_eq!(t.actions.len(), 1, "exactly one Review action");
        assert!(t.actions[0].primary, "Review is the primary action");
        // Held back while the Manager is already open, and right after an Apply.
        s.metadata_mgr.open = true;
        assert!(
            !ids(&s).contains(&ToastId::MetadataPending),
            "hidden while the Manager is open"
        );
        s.metadata_mgr.open = false;
        // Held back while a scan is running (the count is still churning).
        s.scan_progress = Some(soul_player_host::ScanProgress {
            phase: soul_player_host::ScanPhase::Extracting,
            done: 10,
            total: 100,
        });
        assert!(
            !ids(&s).contains(&ToastId::MetadataPending),
            "hidden while a scan is in progress"
        );
        s.scan_progress = None;
        s.metadata_mgr.apply_notice = Some(ApplyNotice::Applied {
            applied: 1,
            failed: 0,
        });
        assert!(
            !ids(&s).contains(&ToastId::MetadataPending),
            "hidden while the apply result toast is up"
        );
        s.metadata_mgr.apply_notice = None;
        // Shown again, then dismissing it silences the session.
        assert!(ids(&s).contains(&ToastId::MetadataPending));
        dismiss(&mut s, ToastId::MetadataPending);
        assert!(
            !ids(&s).contains(&ToastId::MetadataPending),
            "dismissed for the session"
        );
        assert!(s.metadata_pending_toast_dismissed);
    }

    fn local_status(path: &str, available: bool) -> soul_player_host::SourceStatus {
        soul_player_host::SourceStatus {
            path: std::path::PathBuf::from(path),
            enabled: true,
            available,
            track_count: 0,
            kind: soul_player_host::SourceKind::Local {
                path: std::path::PathBuf::from(path),
            },
            remote: None,
            index_skew: None,
        }
    }

    fn remote_status(url: &str, available: bool, checked: bool) -> soul_player_host::SourceStatus {
        soul_player_host::SourceStatus {
            path: std::path::PathBuf::from(url),
            enabled: true,
            available,
            track_count: 0,
            kind: soul_player_host::SourceKind::Remote {
                url: url.to_string(),
            },
            remote: Some(soul_player_host::RemoteHealth {
                online: available,
                latency_ms: None,
                server_version: None,
                index_version: None,
                last_checked_unix: if checked { Some(1) } else { None },
            }),
            index_skew: None,
        }
    }

    fn has_unavailable(s: &State) -> bool {
        active_toasts(s)
            .iter()
            .any(|t| matches!(&t.id, ToastId::SourceUnavailable(_)))
    }

    #[test]
    fn an_unavailable_local_source_raises_a_folder_toast() {
        let mut s = State::new(soul_player_host::PlayerHandle::recording());
        assert!(!has_unavailable(&s), "nothing while all sources load");
        s.sources = vec![local_status("/media/usb/Music", false)];
        let toasts = active_toasts(&s);
        let t = toasts
            .iter()
            .find(|t| matches!(&t.id, ToastId::SourceUnavailable(_)))
            .expect("an unavailable local source raises a toast");
        assert!(
            std::ptr::eq(t.icon, &icons::FOLDER),
            "a local source shows the folder icon"
        );
        assert!(
            t.title.contains("Music"),
            "the toast names the source: {:?}",
            t.title
        );
        let id = t.id.clone();
        dismiss(&mut s, id);
        assert!(
            !has_unavailable(&s),
            "dismissing silences the unavailable-source toast"
        );
    }

    #[test]
    fn an_offline_remote_source_raises_a_cloud_toast() {
        let mut s = State::new(soul_player_host::PlayerHandle::recording());
        s.sources = vec![remote_status("http://nas.local:8080", false, true)];
        let toasts = active_toasts(&s);
        let t = toasts
            .iter()
            .find(|t| matches!(&t.id, ToastId::SourceUnavailable(_)))
            .expect("an offline (probed) remote raises a toast");
        assert!(
            std::ptr::eq(t.icon, &icons::CLOUD),
            "a remote source shows the cloud icon"
        );
    }

    #[test]
    fn a_still_connecting_remote_is_not_toasted() {
        // Unavailable but never probed (no `last_checked`): still connecting, not a failure.
        let mut s = State::new(soul_player_host::PlayerHandle::recording());
        s.sources = vec![remote_status("http://nas.local:8080", false, false)];
        assert!(
            !has_unavailable(&s),
            "a still-connecting remote is not flagged unavailable"
        );
    }

    #[test]
    fn a_disabled_unavailable_source_is_not_toasted() {
        let mut s = State::new(soul_player_host::PlayerHandle::recording());
        let mut st = local_status("/media/usb/Music", false);
        st.enabled = false;
        s.sources = vec![st];
        assert!(
            !has_unavailable(&s),
            "a disabled source is intentionally off, not a load failure"
        );
    }

    #[test]
    fn a_save_failure_raises_a_toast_cleared_by_dismiss() {
        let mut s = State::new(soul_player_host::PlayerHandle::recording());
        assert!(
            !ids(&s)
                .iter()
                .any(|id| matches!(id, ToastId::SourceSaveFailed(_))),
            "nothing by default"
        );
        s.save_failed_notice = Some(std::path::PathBuf::from("/media/usb/Music"));
        let toasts = active_toasts(&s);
        let t = toasts
            .iter()
            .find(|t| matches!(&t.id, ToastId::SourceSaveFailed(_)))
            .expect("a save failure raises a toast");
        assert!(
            std::ptr::eq(t.icon, &icons::FOLDER),
            "the save-failed toast uses the folder icon"
        );
        let id = t.id.clone();
        dismiss(&mut s, id);
        assert!(
            s.save_failed_notice.is_none(),
            "dismissing clears the save-failed notice"
        );
        assert!(
            !active_toasts(&s)
                .iter()
                .any(|t| matches!(&t.id, ToastId::SourceSaveFailed(_))),
            "so the toast is gone"
        );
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
