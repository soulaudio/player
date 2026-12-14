//! Add-source menu + remote-source management for the Music Data settings
//! section: the add-source trigger/menu, the live/offline source rows, remote
//! health, and the connect/reconnect/remove/relogin actions.

use super::*;

/// The key identifying the add-source menu (its open state + panel anchor).
pub(crate) const ADD_SOURCE_MENU: &str = "add-source";

/// `+ Add Source`: a compact primary action button that opens the [`add_source_menu`]
/// **modal dialog** (Local folder, Remote server, and Add music
/// when a managed destination is set). A modal, not an anchored menu, so the choices
/// read as a proper dialog and stay centered + legible at any card width. The visible
/// text is a child, so the control carries an explicit a11y label. `ADD_SOURCE_MENU` is
/// still the open-state key (via `toggle_dropdown`); the overlay renders it as a modal.
pub(crate) fn add_source_trigger(p: &Palette) -> El {
    row()
        .key(ADD_SOURCE_MENU)
        .role("button")
        .label(t!("settings.addSource").to_string())
        .focusable(true)
        .center_y()
        .px(space::MD)
        .py(space::SM)
        .radius(radius::SM)
        .fill(p.primary)
        .cursor(Cursor::Pointer)
        .child(text(t!("settings.addSource").to_string()).color(p.bg))
        .on_press(open_add_source_menu)
}

/// Open the add-source menu, unless the source cap is already reached, in which case raise a
/// notice instead of the menu. Adding a 17th source would exceed the core's compound-id source
/// slots ([`soul_player_host::MAX_SOURCES`]) and panic the scan, so the add is refused at the
/// host too; this just explains why up front rather than letting the user pick a folder that
/// then silently fails.
pub(crate) fn open_add_source_menu(s: &mut State) {
    if s.host.source_count() >= soul_player_host::MAX_SOURCES {
        s.source_limit_notice = true;
    } else {
        s.source_limit_notice = false;
        crate::toggle_dropdown(s, ADD_SOURCE_MENU);
    }
}

/// An add-source option's label stacked over a one-line description, growing to fill
/// the row so any trailing chip sits at the right edge. The description makes each
/// choice self-explanatory (and, when disabled, says what to set up first).
pub(crate) fn source_option_text(
    label: String,
    desc: String,
    label_color: Color,
    p: &Palette,
) -> El {
    col()
        .grow(1.0)
        .gap(space::XXS)
        .child(text(label).color(label_color))
        .child(text(desc).font(type_::LABEL).color(p.text_secondary))
}

/// The add-source menu's floating panel, **mount at the window root** via
/// [`settings_overlays`], exactly like [`dropdown::panel`], so it escapes the
/// settings scroll clip. It mirrors `panel`'s styling (anchored under the trigger,
/// focus-trapped, card surface + border + radius, modal dismiss) but carries two
/// bespoke rows rather than a uniform choice list:
/// - **Local folder…**, focusable; closes the menu, then opens the native folder
///   dialog and folds the pick in (the flow the old button used).
/// - **Remote server…**: focusable; closes the menu, then opens the
///   [`remote_form_overlay`] connect form.
pub(crate) fn add_source_menu(s: &State, p: &Palette) -> El {
    let local = row()
        .key("add-source-opt-local")
        .role("option")
        .label(t!("settings.addLocalFolder").to_string())
        .focusable(true)
        .w_full()
        .center_y()
        .gap(space::SM)
        .px(space::MD)
        .py(space::SM)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        // Same hover wash as `dropdown::panel`'s rows, so the menu reads identically.
        .hover(p.fg.alpha(0.06))
        .child(icon(&icons::FOLDER, 16.0).color(p.text_secondary))
        .child(source_option_text(
            t!("settings.addLocalFolder").to_string(),
            t!("settings.addLocalFolderDesc").to_string(),
            p.fg,
            p,
        ))
        .on_press_tx(|s: &mut State, tx: &mut Tx| {
            // Close the menu before the dialog so it isn't left open behind it.
            close_dropdown(s);
            tx.open_folder(
                FileDialogOptions {
                    title: t!("settings.addFolderDialog").to_string(),
                    ..Default::default()
                },
                |s: &mut State, result, _tx| {
                    if let Ok(Some(path)) = result {
                        // Show the new source in the card RIGHT AWAY (a count-0 row with a
                        // "Scanning…" line), not only once its scan returns the WatchUpdate.
                        crate::add_local_source_optimistic(s, &path);
                        // STREAMING: a freshly-added root is cold, so the scan publishes the
                        // library folder-by-folder (and within a large folder) via `apply_partial`,
                        // filling Albums / Artists / Tracks AS it indexes instead of leaving them
                        // empty until the scan finishes - matching the Rescan and startup paths.
                        // The terminal `apply_and_save` lands the authoritative library AND persists
                        // the new source set (an add changes the set; a Rescan, which doesn't, ends
                        // on `apply_watch`).
                        crate::scan_in_background_streaming(
                            s,
                            move |h, on_partial| h.add_folder_streaming(&path, on_partial),
                            crate::apply_partial,
                            apply_and_save,
                            log_scan_error,
                        );
                    }
                },
            );
        });
    let remote = row()
        .key("add-source-opt-remote")
        .role("option")
        .focusable(true)
        .label(t!("settings.addRemoteServer").to_string())
        .w_full()
        .center_y()
        .gap(space::SM)
        .px(space::MD)
        .py(space::SM)
        .radius(radius::SM)
        .cursor(Cursor::Pointer)
        // Same hover wash as `dropdown::panel`'s rows, so the menu reads identically.
        .hover(p.fg.alpha(0.06))
        .child(icon(&icons::SERVER, 16.0).color(p.text_secondary))
        .child(source_option_text(
            t!("settings.addRemoteServer").to_string(),
            t!("settings.addRemoteServerDesc").to_string(),
            p.fg,
            p,
        ))
        .on_press(open_remote_form);
    // The dialog card: a title over the option rows. `modal` traps focus, makes the
    // background inert, and dismisses on Escape or an outside (scrim) press.
    let dialog = col()
        .key(format!("{ADD_SOURCE_MENU}-menu"))
        .focus_group()
        .focus_return(ADD_SOURCE_MENU.to_string())
        // Sized to fit the full (localized) rows, the labels no longer truncate, so a
        // generous max keeps even the longest translation + its trailing chip on one
        // line; the min keeps it dialog-like when the labels are short.
        .min_w(340.0)
        .max_w(540.0)
        .fill(p.card)
        .radius(radius::MD)
        .border_sides([1.0; 4], p.border)
        .padding(space::LG)
        .gap(space::XS)
        .min_h(space::NONE)
        .child(
            text(t!("settings.addSourceTitle").to_string())
                .font(type_::ITEM_STRONG)
                .color(p.fg),
        )
        .child(local)
        .child(remote)
        .child(add_music_row(s, p))
        .modal(true, close_dropdown);
    // A dimming scrim filling the window, centering the dialog.
    col()
        .key(format!("{ADD_SOURCE_MENU}-scrim"))
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .center()
        .fill(Color::BLACK.alpha(0.45))
        .child(dialog)
}

/// The Connect button: like `organize_button` while idle, but while
/// `connecting` it switches to the "waiting for your browser" label and
/// drops `focusable`/`on_press`/`cursor` in favour of a dimmed, inert state,
/// the same enabled/disabled shape `player.rs`'s `transport_button` uses for
/// a control with nothing to invoke right now.
pub(crate) fn remote_connect_button(connecting: bool, p: &Palette) -> El {
    let label = if connecting {
        t!("settings.remoteConnecting").to_string()
    } else {
        t!("settings.remoteConnect").to_string()
    };
    let base = el()
        .key("remote-connect")
        .role("button")
        .label(label.clone())
        .focusable(!connecting)
        .px(space::LG)
        .py(space::SM)
        .radius(radius::SM)
        .fill(if connecting { p.muted } else { p.primary })
        .child(text(label).font(type_::LABEL).color(if connecting {
            p.text_secondary
        } else {
            p.bg
        }));
    if connecting {
        base.opacity(fx::DISABLED)
    } else {
        base.cursor(Cursor::Pointer)
            .hover(p.bg.alpha(fx::HOVER_FILL))
            .press(p.bg.alpha(fx::PRESS_FILL))
            .on_press(connect_remote_source)
    }
}

/// The Remote server connect form: a small centered card over a dim scrim,
/// mounted on the root overlay layer (via [`settings_overlays`]) once
/// [`open_remote_form`] sets `State::remote_form_open`. A single labelled
/// field (server URL) over a Cancel / Connect button row, there is no
/// username/password field, since signing in happens in the system browser
/// (OAuth), not the app. Connect reads the URL and calls the host off-thread
/// (`connect_remote_source`); while that's in flight `remote_connecting`
/// swaps the Connect button for a disabled "waiting for your browser" state
/// and a status line replaces where an error would show. A failed attempt's
/// message shows inline above the buttons without closing the form. `modal`
/// traps focus, dims the background, and dismisses on Escape or an outside
/// (scrim) press, same as the add-source dialog.
pub(crate) fn remote_form_overlay(s: &State, p: &Palette) -> Option<El> {
    if !s.remote_form_open {
        return None;
    }
    let field = dialog::labeled_field(
        t!("settings.remoteUrlLabel").to_string(),
        text_input(&s.remote_url_buf, type_::BODY)
            .key("remote-url")
            .label(t!("settings.remoteUrlLabel").to_string())
            .single_line()
            .on_edit(|s: &mut State| &mut s.remote_url_buf)
            .on_submit(|s: &mut State, _tx| connect_remote_source(s)),
        p,
    );
    let mut panel = dialog::card("remote-form", dialog::W_SM, p)
        .focus_return(ADD_SOURCE_MENU.to_string())
        .child(dialog::heading(
            t!("settings.remoteConnectTitle").to_string(),
            Some(t!("settings.remoteConnectHint").to_string()),
            p,
        ))
        .child(field);
    if s.remote_connecting {
        panel = panel.child(
            text(t!("settings.remoteConnecting").to_string())
                .key("remote-connecting-status")
                .font(type_::CAPTION)
                .color(p.text_secondary)
                .wrap(),
        );
    } else if let Some(msg) = &s.remote_error {
        panel = panel.child(
            text(t!("settings.remoteConnectError", error => msg).to_string())
                .key("remote-error")
                .font(type_::CAPTION)
                .color(p.accent)
                .wrap(),
        );
    }
    panel = panel.child(dialog::footer(vec![
        dialog::button(
            "remote-cancel",
            t!("settings.cancel").to_string(),
            false,
            true,
            p,
            close_remote_form,
        ),
        remote_connect_button(s.remote_connecting, p),
    ]));
    Some(dialog::scrim("remote-form", panel, close_remote_form))
}

/// The **Add music…** menu row: it runs the managed-library organizer (the
/// write-path copy/move) over a chosen set of files. It only works once a
/// managed destination is configured, so without one it renders as a disabled
/// hint (not focusable, dimmed, with a "Set a destination first" chip); with a
/// destination it is a focusable option that closes the menu and opens the
/// organize modal (`organize_begin`).
pub(crate) fn add_music_row(s: &State, p: &Palette) -> El {
    let base = row()
        .key("add-source-opt-organize")
        .role("option")
        .label(t!("settings.addMusic").to_string())
        .w_full()
        .center_y()
        .gap(space::SM)
        .px(space::MD)
        .py(space::SM)
        .radius(radius::SM);
    if s.managed_dest.is_some() {
        base.focusable(true)
            .cursor(Cursor::Pointer)
            .hover(p.fg.alpha(0.06))
            .child(icon(&icons::MUSIC, 16.0).color(p.text_secondary))
            .child(source_option_text(
                t!("settings.addMusic").to_string(),
                t!("settings.addMusicDesc").to_string(),
                p.fg,
                p,
            ))
            .on_press_tx(|s: &mut State, tx: &mut Tx| {
                // Close the menu before the dialog so it isn't left open behind it.
                close_dropdown(s);
                tx.open_folder(
                    FileDialogOptions {
                        title: t!("settings.addMusicDialog").to_string(),
                        ..Default::default()
                    },
                    |s: &mut State, result, _tx| {
                        // Only proceed once a source is picked AND a destination +
                        // app handle are available (the handle lets the worker post
                        // the computed plan back onto the main thread).
                        if let Ok(Some(src_dir)) = result
                            && let (Some(handle), Some(dest)) =
                                (s.app_handle.clone(), s.managed_dest.clone())
                        {
                            // Show the scanning/planning modal immediately, then do
                            // the scan + plan off-thread so the UI never blocks.
                            organize_begin(s);
                            let template_id = s.managed_template.clone();
                            let strategy = s.managed_strategy;
                            std::thread::spawn(move || {
                                let plan = plan_import(&src_dir, &dest, &template_id, strategy);
                                handle.update(move |s: &mut State, _tx| {
                                    organize_ready(s, plan, &template_id);
                                });
                            });
                        }
                    },
                );
            })
    } else {
        // No destination yet: dimmed + not focusable, its description explaining what to
        // set up first (clearer than a cryptic trailing chip).
        base.child(icon(&icons::MUSIC, 16.0).color(p.text_secondary))
            .child(source_option_text(
                t!("settings.addMusic").to_string(),
                t!("settings.setDestinationFirst").to_string(),
                p.text_secondary,
                p,
            ))
    }
}

/// Re-aggregate the current watched set, picks up files added/removed on disk
/// and roots that came back online. The set is unchanged, so no save (apply_watch,
/// not apply_and_save).
pub(crate) fn rescan_button(s: &State, p: &Palette) -> El {
    // While a scan is running, this control becomes a Stop button that cancels it: the scan
    // held the store lock for its whole run, so this is how a scan is stopped (and how a
    // source removed mid-scan takes effect without waiting for the scan to finish).
    if s.scan_progress.is_some() || !s.scanning_sources.is_empty() {
        return el()
            .key("stop-scan")
            .role("button")
            .label(t!("settings.stopScan").to_string())
            .focusable(true)
            .px(space::MD)
            .py(space::SM)
            .radius(radius::SM)
            .fill(p.muted)
            .center()
            .cursor(Cursor::Pointer)
            .child(text(t!("settings.stopScan").to_string()).color(p.fg))
            .on_press(|s: &mut State| crate::stop_scan(s));
    }
    el().key("rescan-sources")
        .role("button")
        .label(t!("settings.rescan").to_string())
        .focusable(true)
        .px(space::MD)
        .py(space::SM)
        .radius(radius::SM)
        .fill(p.muted)
        .center()
        .cursor(Cursor::Pointer)
        .child(text(t!("settings.rescan").to_string()).color(p.fg))
        .on_press(|s: &mut State| {
            // Reconcile the current configured set (set_folders preserves each
            // source's enabled flag), re-aggregating files/roots that changed on
            // disk. The set itself is unchanged, so no save (apply_watch).
            // ONLY local roots: `set_folders` manages the watched-FOLDER set, so a
            // remote source's synthetic path must be excluded, passing it here
            // would re-add the remote's URL as a bogus local folder (and leave the
            // real remote in place), duplicating the source.
            let roots: Vec<std::path::PathBuf> = s
                .sources
                .iter()
                .filter(|x| matches!(x.kind, SourceKind::Local { .. }))
                .map(|x| x.path.clone())
                .collect();
            // Each rescanned root shows its own "Scanning…" line while the reconcile runs.
            crate::mark_sources_scanning(s, roots);
            // Off the UI thread: a reconcile of a big library must not freeze the
            // window, and running it in the background lets the title-bar activity
            // widget animate while it scans. STREAMING: the same full rescan of the
            // unchanged config, but it reports one grand total and fills folder-by-folder
            // (and within a cold folder); `apply_partial` is monotonic, so an existing
            // library never flickers during a warm rescan.
            crate::scan_in_background_streaming(
                s,
                |h, on_partial| h.rescan_sources_streaming(on_partial),
                crate::apply_partial,
                apply_watch,
                log_scan_error,
            );
            // A Rescan should also pull fresh from every connected remote, not
            // just re-aggregate local roots (set_folders rebuilds remote tracks
            // from already-fetched blobs and would miss server-side additions).
            // Force-resync each enabled remote via the shared, guarded reconnect
            // path (off the UI thread, like the local reconcile above).
            for url in crate::enabled_remote_urls(s) {
                crate::reconnect_remote_now(s, url);
            }
        })
}

/// Side of the per-source enable/disable toggle box, a small square checkbox
/// sized to seat the check glyph, consistent with the app's other inline icons.
pub(crate) const TOGGLE_PX: f32 = 20.0;
/// The check glyph inside the enable toggle.
pub(crate) const TOGGLE_ICON_PX: f32 = 14.0;

/// Side of the remote online/offline status dot, small, since a remote row
/// shows it ALONGSIDE the same enable/disable toggle a local row has (the
/// dot is reachability; the toggle is user intent, see `live_source_row`'s
/// leading slot). Diameter, not a radius token: a circular control uses
/// `size * 0.5` for its corner radius.
pub(crate) const HEALTH_DOT_PX: f32 = 10.0;

/// `url`'s host (and port, if non-default), for a remote row's title line, a
/// bare `https://` isn't informative, but the whole URL (shown in full below,
/// as the "path" line) is more than a title needs. Falls back to the whole
/// `url` if it carries no recognizable scheme.
pub(crate) fn display_host(url: &str) -> String {
    let without_scheme = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    without_scheme
        .split('/')
        .next()
        .unwrap_or(without_scheme)
        .to_string()
}

/// A small Local/Remote pill identifying a source row's [`SourceKind`], the
/// "clear local/remote distinction" the Inc-2 program spec asks for. Styled
/// like the row's other chips (`enable`/`remove`): a filled, rounded box
/// around a short label. Remote reads in the accent color so it stands out
/// as the kind with telemetry attached.
pub(crate) fn source_kind_badge(index: usize, kind: &SourceKind, p: &Palette) -> El {
    let (label, color) = match kind {
        SourceKind::Local { .. } => (t!("settings.sourceLocal").to_string(), p.text_secondary),
        SourceKind::Remote { .. } => (t!("settings.sourceRemote").to_string(), p.accent),
    };
    el().key(format!("source-badge-{index}"))
        .px(space::XS)
        .py(space::XXS)
        .radius(radius::FULL)
        .fill(p.muted)
        .child(text(label).font(type_::LABEL).color(color))
}

/// A remote row's online/offline status dot, green while the last probe
/// succeeded, dim otherwise. Not rendered for a local source (locality has no
/// "online" concept); carries an accessible label since color alone isn't.
pub(crate) fn health_dot(index: usize, online: bool, p: &Palette) -> El {
    el().key(format!("source-online-{index}"))
        .role("status")
        .label(if online {
            t!("settings.remoteOnline").to_string()
        } else {
            t!("settings.offline").to_string()
        })
        .size(HEALTH_DOT_PX, HEALTH_DOT_PX)
        .radius(HEALTH_DOT_PX * 0.5)
        .fill(if online { p.online } else { p.text_secondary })
}

/// Round-trip latency as `"{ms}ms"`, or an em-dash placeholder when the
/// remote has never answered a probe (offline, or not yet checked), mirrors
/// the band-table's own ", " convention for an unset numeric value. Plain text,
/// not localized: a unit abbreviation and a glyph, not prose.
pub(crate) fn latency_text(latency_ms: Option<u64>) -> String {
    match latency_ms {
        Some(ms) => format!("{ms}ms"),
        None => "—".to_string(),
    }
}

/// Seconds since the Unix epoch, for [`relative_time`]. Falls back to 0 on a
/// clock set before the epoch rather than panicking, this is display-only.
pub(crate) fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// `then` (a [`RemoteHealth::last_checked_unix`]) as a short, localized
/// relative time against `now`, "just now" / "%{count}m ago" / "%{count}h
/// ago" / "%{count}d ago". `None` (never probed) reads as the same em-dash
/// placeholder [`latency_text`] uses for "no value yet".
pub(crate) fn relative_time(now: u64, then: Option<u64>) -> String {
    let Some(then) = then else {
        return "—".to_string();
    };
    let secs = now.saturating_sub(then);
    if secs < 60 {
        t!("settings.justNow").to_string()
    } else if secs < 3600 {
        t!("settings.minutesAgo", count => secs / 60).to_string()
    } else if secs < 86_400 {
        t!("settings.hoursAgo", count => secs / 3600).to_string()
    } else {
        t!("settings.daysAgo", count => secs / 86_400).to_string()
    }
}

/// The compact data line under a remote source's identity, the telemetry the
/// Inc-2 program spec asks for: round-trip latency, the server's own crate
/// version, and a relative "last checked" time, read straight off
/// [`RemoteHealth`]. One row, wrapping (`flex_wrap`) so a narrow pane drops
/// items to a second line instead of overflowing, not a wall of text.
pub(crate) fn remote_health_line(index: usize, health: &RemoteHealth, p: &Palette) -> El {
    let version = health
        .server_version
        .clone()
        .unwrap_or_else(|| "—".to_string());
    row()
        .key(format!("source-health-{index}"))
        .gap(space::SM)
        .flex_wrap()
        .child(
            text(latency_text(health.latency_ms))
                .key(format!("source-latency-{index}"))
                .font(type_::LABEL.mono())
                .color(p.text_secondary),
        )
        .child(
            text(version)
                .key(format!("source-version-{index}"))
                .font(type_::LABEL.mono())
                .color(p.text_secondary),
        )
        .child(
            text(relative_time(now_unix(), health.last_checked_unix))
                .key(format!("source-last-checked-{index}"))
                .font(type_::CAPTION)
                .color(p.text_secondary),
        )
}

/// Whether `status` (a remote's [`SourceStatus`]) has nothing useful to show
/// on its health line yet, either it has never been probed at all (fresh
/// off a connect, before the first `/v0/ping` lands) or a manual
/// reconnect/resync is currently in flight for this already-live row
/// (`url` present in `reconnecting`, i.e. `State::remote_reconnecting`).
/// `false` for a local source (no health line to begin with). The two cases
/// [`live_source_row`] swaps [`remote_health_line`]'s latency/version/
/// last-checked trio for a "Connecting…"/"Syncing…" state instead, without
/// this, a freshly-connected remote (or one mid-resync) renders as three
/// ", " placeholders at once, read by users as "broken", not "loading" (the
/// "when I log in the scanning should have better loading than just
/// '- - -'" report this fixes).
pub(crate) fn remote_row_is_loading(status: &SourceStatus, reconnecting: &[String]) -> bool {
    let SourceKind::Remote { url } = &status.kind else {
        return false;
    };
    let never_probed = status
        .remote
        .as_ref()
        .is_some_and(|h| h.last_checked_unix.is_none());
    never_probed || reconnecting.iter().any(|u| u == url)
}

/// Whether ANY configured remote currently warrants the Sources row's
/// "Connecting…"/"Syncing…" loading state ([`remote_row_is_loading`]), used
/// by the app's per-frame poll ([`crate::spectrum_poll`]) to keep the
/// shared activity pulse (`State::scan_anim`) animating while at least one
/// remote row shows it, mirroring the title-bar scan widget's own
/// `scan_progress.is_some()` gate.
pub(crate) fn any_remote_row_is_loading(s: &State) -> bool {
    s.sources
        .iter()
        .any(|st| remote_row_is_loading(st, &s.remote_reconnecting))
}

/// The Sources row health line's "still establishing" state ([`live_source_row`],
/// swapped in for [`remote_health_line`] while [`remote_row_is_loading`] is
/// true): a pulsing activity glyph (the title bar's own `ACTIVITY` icon,
/// breathing on `anim`, `State::scan_anim`, the same formula
/// `titlebar::scan_activity` uses) plus the loading word, instead of
/// latency/version/last-checked reading as three dashes at once.
pub(crate) fn remote_loading_line(index: usize, anim: f32, label: String, p: &Palette) -> El {
    let icon_op = 0.5 + 0.5 * (0.5 + 0.5 * (anim * 4.2).sin());
    row()
        .key(format!("source-loading-{index}"))
        .gap(space::XS)
        .center_y()
        .child(icon(&icons::ACTIVITY, 12.0).color(p.accent.alpha(icon_op)))
        .child(
            text(label)
                .key(format!("source-loading-label-{index}"))
                .font(type_::LABEL)
                .color(p.text_secondary),
        )
}

/// Whether this LOCAL source root is currently mid-scan (in `State::scanning_sources`),
/// so [`live_source_row`] shows its own "Scanning…" line. Always false for a remote
/// (remotes use [`remote_row_is_loading`]'s "Connecting…/Syncing…" instead).
pub(crate) fn local_source_is_scanning(s: &State, status: &SourceStatus) -> bool {
    matches!(&status.kind, SourceKind::Local { path } if s.scanning_sources.iter().any(|q| q == path))
}

/// A LOCAL source's "Scanning…" line, the local mirror of [`remote_loading_line`]: a
/// pulsing activity glyph plus the label, showing `done/total` when the caller passes a
/// determinate `count` and a plain "Scanning…" otherwise. The caller only supplies a
/// count when this is the sole source scanning (the host aggregates one figure across
/// all scanning roots, so it is only truthful for a single in-flight root); concurrent
/// rescans stay indeterminate. `count` is `(done, total)` or `None`.
pub(crate) fn source_scanning_line(
    index: usize,
    anim: f32,
    count: Option<(usize, usize)>,
    p: &Palette,
) -> El {
    let icon_op = 0.5 + 0.5 * (0.5 + 0.5 * (anim * 4.2).sin());
    let label = match count {
        Some((done, total)) if total > 0 => {
            t!("settings.scanningCount", done => done, total => total).to_string()
        }
        _ => t!("settings.scanningRow").to_string(),
    };
    row()
        .key(format!("source-scanning-{index}"))
        .gap(space::XS)
        .center_y()
        .child(icon(&icons::ACTIVITY, 12.0).color(p.accent.alpha(icon_op)))
        .child(
            text(label)
                .key(format!("source-scanning-label-{index}"))
                .font(type_::LABEL)
                .color(p.text_secondary),
        )
}

/// One row to render in the Sources card: a live source from `s.sources`
/// (local, or a currently-connected remote), [`SourceRow::Live`], or a
/// persisted remote URL with no live entry, [`SourceRow::Offline`] (Inc 6).
/// See [`merged_source_rows`].
pub(crate) enum SourceRow<'a> {
    Live(&'a SourceStatus),
    Offline(&'a str),
}

/// Normalizes a remote URL for equality comparisons only (never for
/// display or for the host, which does its own normalizing): trims a single
/// trailing `/`, the one variance a persisted URL and a live one can differ
/// by (the host normalizes the same way in
/// `add_remote_source_with_tokens`/`remove_remote_source`). Mirrors that
/// host-side `trim_end_matches('/')` so a persisted `http://h:8080` and a
/// live `http://h:8080/` are recognized as the same source here too.
pub(crate) fn normalize_remote_url(url: &str) -> &str {
    url.trim_end_matches('/')
}

/// `s.sources` (live: local roots + currently-connected remotes) followed by
/// every persisted remote URL (`s.remote_urls`, seeded from
/// `config::load_remotes()` by `reconnect_remotes_on_startup`) that has no
/// live entry, so a remote that failed to reconnect at launch, or is still
/// mid-reconnect, keeps showing up with an offline row and a Reconnect
/// action instead of silently vanishing from the Sources list (Inc 6). Live
/// rows keep the host's own order; offline rows are appended in the order
/// they were added, so the ordering never reshuffles as health changes.
///
/// Both comparisons are normalized ([`normalize_remote_url`]) and the
/// offline pass itself dedupes, so sources never duplicate even if
/// `s.remote_urls` and a live entry (or two `remote_urls` entries) differ
/// only by a trailing slash, or `remote_urls` somehow carries the same URL
/// twice: at most one row per distinct normalized URL, ever.
pub(crate) fn merged_source_rows(s: &State) -> Vec<SourceRow<'_>> {
    let mut rows: Vec<SourceRow> = s.sources.iter().map(SourceRow::Live).collect();
    let mut offline_seen: Vec<&str> = Vec::new();
    for url in &s.remote_urls {
        let normalized = normalize_remote_url(url);
        let connected = s.sources.iter().any(|st| {
            matches!(&st.kind, SourceKind::Remote { url: live } if normalize_remote_url(live) == normalized)
        });
        if connected {
            continue;
        }
        if offline_seen.contains(&normalized) {
            continue;
        }
        offline_seen.push(normalized);
        rows.push(SourceRow::Offline(url));
    }
    rows
}

/// One source row, dispatching to [`live_source_row`] or
/// [`offline_remote_row`] depending on which [`SourceRow`] variant
/// [`merged_source_rows`] produced for this position. `index` is this row's
/// position in the MERGED list, not necessarily `s.sources`', used only to
/// key its controls uniquely within the card.
pub(crate) fn source_row(s: &State, p: &Palette, row: &SourceRow<'_>, index: usize) -> El {
    match row {
        SourceRow::Live(status) => live_source_row(s, p, status, index),
        SourceRow::Offline(url) => offline_remote_row(s, p, url, index),
    }
}

/// The enable/disable checkbox shared by a local root's and a remote
/// server's leading slot: a small square, filled and checked when `enabled`,
/// outline-only (muted fill, no check) when not, labelled for a11y, keyed
/// `enable-{index}` regardless of kind so a test (or a screen reader) finds
/// the same control shape on either row type. `on_toggle` carries the
/// kind-specific side effect ([`live_source_row`]'s two match arms); this
/// only renders the box and wires the press.
pub(crate) fn source_enable_toggle(
    index: usize,
    enabled: bool,
    p: &Palette,
    on_toggle: impl Fn(&mut State) + 'static,
) -> El {
    let mut toggle = el()
        .key(format!("enable-{index}"))
        .role("button")
        .label(if enabled {
            t!("settings.disableSource").to_string()
        } else {
            t!("settings.enableSource").to_string()
        })
        .focusable(true)
        .size(TOGGLE_PX, TOGGLE_PX)
        .radius(radius::XS)
        .center()
        .cursor(Cursor::Pointer)
        .fill(if enabled { p.primary } else { p.muted })
        .on_press(on_toggle);
    if enabled {
        toggle = toggle.child(icon(&icons::CHECK, TOGGLE_ICON_PX).color(p.bg));
    }
    toggle
}

/// A live source row (local, or a currently-connected remote): a Local/Remote
/// badge, a leading control (the enable/disable toggle for a local root; the
/// online/offline dot for a remote server), the source's name over its full
/// path/URL, a per-source track count, a remote's health/telemetry line (plus
/// an "update available" cue, see [`remote_update_available`], when its
/// live index version has moved past the one last synced), an "offline"
/// badge if a LOCAL root is currently unreachable, and a trailing remove/
/// disconnect control that drops the source and re-aggregates.
pub(crate) fn live_source_row(s: &State, p: &Palette, status: &SourceStatus, index: usize) -> El {
    let enabled = status.enabled;
    let unavailable = !status.available;
    let is_remote = matches!(status.kind, SourceKind::Remote { .. });

    // A local source's title/subtitle is its basename over its full path (as
    // before); a remote has no filesystem path, so its title is the host and
    // the subtitle is the full base URL.
    let (name, full_path) = match &status.kind {
        SourceKind::Local { path } => (basename(path), path.to_string_lossy().into_owned()),
        SourceKind::Remote { url } => (display_host(url), url.clone()),
    };

    // Leading control: the enable/disable toggle, for EITHER kind now (a
    // remote keeps its health dot alongside, toggle is user intent on/off,
    // dot is live reachability, and both read as useful at once). A local
    // root's toggle flips `set_folder_enabled` + rescans; a remote's flips
    // `set_remote_enabled` (sync, no network, just excludes its already-
    // fetched blobs from the aggregate) and persists via config.
    let leading = match &status.kind {
        SourceKind::Local { path } => {
            let toggle_for = path.clone();
            source_enable_toggle(index, enabled, p, move |st: &mut State| {
                let toggle_for = toggle_for.clone();
                // Re-enabling a root rescans it to re-contribute its tracks; show its
                // "Scanning…" line while that runs. (Disabling is cheap, but the marker
                // is cleared by the same completing apply_watch either way.)
                if !enabled {
                    crate::mark_sources_scanning(st, [toggle_for.clone()]);
                }
                scan_in_background(
                    st,
                    move |h| h.set_folder_enabled(&toggle_for, !enabled),
                    apply_and_save,
                    log_scan_error,
                );
            })
        }
        // A remote's leading slot is JUST the toggle, same shape/position as a
        // local root, its online/offline dot lives on the health line below
        // (next to the latency/version it describes), not crammed beside the box.
        SourceKind::Remote { url } => {
            let url_for = url.clone();
            source_enable_toggle(index, enabled, p, move |st: &mut State| {
                toggle_remote_enabled(st, url_for.clone(), !enabled);
            })
        }
    };

    // Name + kind badge over full path/URL. A disabled source reads inactive,
    // so its name dims to the secondary colour. Both lines truncate and the
    // column grows + shrinks to zero so a long path/URL can't shove the
    // count / ✕ off the card.
    let name_color = if enabled { p.fg } else { p.text_secondary };
    let mut identity = col()
        .grow(1.0)
        .min_w(space::NONE)
        .child(
            row()
                .gap(space::XS)
                .center_y()
                .child(text(name).font(type_::ITEM).color(name_color).truncate())
                .child(source_kind_badge(index, &status.kind, p)),
        )
        .child(
            text(full_path)
                .font(type_::CAPTION)
                .color(p.text_secondary)
                .truncate(),
        );
    // A LOCAL root mid-scan (fresh add, rescan, or re-enable) shows its own "Scanning…"
    // line with the running count, so each source surfaces its OWN progress, not just the
    // one global title-bar widget. A remote uses its "Connecting…/Syncing…" line below.
    if local_source_is_scanning(s, status) {
        // The host aggregates ONE scan count across every scanning root (core scans
        // roots sequentially, each resetting its own done/total), so the shared figure
        // only truthfully describes THIS row when it is the sole source in flight. With
        // more than one root scanning at once we drop to an indeterminate "Scanning…"
        // rather than paint every row with whichever root the aggregate happens to be on.
        let count = (s.scanning_sources.len() == 1)
            .then(|| s.scan_progress.as_ref().map(|pr| (pr.done, pr.total)))
            .flatten();
        identity = identity.child(source_scanning_line(index, s.scan_anim, count, p));
    }
    if let Some(health) = &status.remote {
        // Loading: a remote with nothing useful to show yet, never
        // probed (fresh off a connect) or a manual reconnect/resync in
        // flight for this already-live row, gets a "Connecting…"/
        // "Syncing…" line instead of the latency/version/last-checked trio,
        // which would otherwise render as three ", " placeholders at once.
        let loading = remote_row_is_loading(status, &s.remote_reconnecting);
        let is_reconnecting = match &status.kind {
            SourceKind::Remote { url } => s.remote_reconnecting.iter().any(|u| u == url),
            SourceKind::Local { .. } => false,
        };
        let line = if loading {
            let label = if is_reconnecting {
                t!("settings.syncingRow").to_string()
            } else {
                t!("settings.connectingRow").to_string()
            };
            remote_loading_line(index, s.scan_anim, label, p)
        } else {
            remote_health_line(index, health, p)
        };
        // The online/offline dot leads the telemetry line it describes.
        identity = identity.child(
            row()
                .gap(space::XS)
                .center_y()
                .child(health_dot(index, health.online, p))
                .child(line),
        );
        // The server's index is another format version: its tracks are missing
        // until one side updates, so say which.
        if let Some(skew) = status.index_skew {
            identity = identity.child(
                text(index_skew_text(skew))
                    .key(format!("source-index-skew-{index}"))
                    .font(type_::CAPTION)
                    .color(p.warning)
                    .wrap(),
            );
        }
        if let SourceKind::Remote { url } = &status.kind
            && health.online
            && remote_update_available(s, url, health)
        {
            let reconnecting = s.remote_reconnecting.iter().any(|u| u == url);
            identity = identity.child(
                row()
                    .key(format!("remote-update-{index}"))
                    .gap(space::SM)
                    .center_y()
                    .child(
                        text(t!("settings.remoteUpdateAvailable").to_string())
                            .font(type_::CAPTION)
                            .color(p.accent),
                    )
                    .child(remote_reconnect_button(
                        index,
                        url,
                        t!("settings.syncNow").to_string(),
                        reconnecting,
                        p,
                    )),
            );
        }
    }

    let mut r = row()
        // Key by POSITION, not basename: two sources can share a final path
        // component (D:\Music and E:\Music), and duplicate sibling keys are a
        // Rune hazard. `index` is unique within the card.
        .key(format!("source-{index}"))
        .gap(space::MD)
        .center_y()
        .padding(space::SM)
        .child(leading)
        .child(identity)
        .child(
            // Keyed so tests can assert the count renders without depending on the
            // (localized) label text.
            el().key(format!("count-{index}")).child(
                text(t!("settings.trackCount", count => status.track_count).to_string())
                    .font(type_::CAPTION)
                    .color(p.text_secondary),
            ),
        );
    // The health line + dot already surface a remote's offline state; this
    // generic badge stays for an unreachable LOCAL root (an unplugged drive)
    // only, so a remote doesn't show the same signal twice.
    if unavailable && !is_remote {
        r = r.child(
            el().key(format!("offline-{index}"))
                .child(text(t!("settings.offline").to_string()).color(p.text_secondary)),
        );
    }
    match &status.kind {
        SourceKind::Local { path } => {
            let remove_for = path.clone();
            r.child(
                el().key(format!("remove-{index}"))
                    .role("button")
                    .label(t!("queue.remove").to_string())
                    .focusable(true)
                    .padding(space::SNUG)
                    .radius(radius::SM)
                    .fill(p.muted)
                    .cursor(Cursor::Pointer)
                    .child(text("✕").color(p.text_secondary))
                    .on_press(move |st: &mut State| {
                        let remove_for = remove_for.clone();
                        scan_in_background(
                            st,
                            move |h| h.remove_folder(&remove_for),
                            apply_and_save,
                            log_scan_error,
                        );
                    }),
            )
        }
        SourceKind::Remote { url } => r.child(remote_remove_button(index, url, p)),
    }
}

/// A persisted remote with no live entry, it failed to reconnect at
/// launch, or a manual reconnect attempt is still in flight (Inc 6): the
/// row that keeps a configured remote from silently disappearing. Shows the
/// same Remote badge and offline dot a reachable-but-currently-down remote
/// would (no latency, there has been no successful probe yet to read one
/// from), the full URL, an "offline"/"reconnecting…" status line, and
/// Reconnect + Disconnect actions. `index` is this row's position in
/// [`merged_source_rows`]' merged list (not `s.sources`'), used only to key
/// its controls uniquely.
pub(crate) fn offline_remote_row(s: &State, p: &Palette, url: &str, index: usize) -> El {
    let reconnecting = s.remote_reconnecting.iter().any(|u| u == url);
    let status_text = if reconnecting {
        t!("settings.reconnecting").to_string()
    } else {
        t!("settings.offline").to_string()
    };
    let kind = SourceKind::Remote {
        url: url.to_string(),
    };
    let identity = col()
        .grow(1.0)
        .min_w(space::NONE)
        .child(
            row()
                .gap(space::XS)
                .center_y()
                .child(
                    text(display_host(url))
                        .font(type_::ITEM)
                        .color(p.text_secondary)
                        .truncate(),
                )
                .child(source_kind_badge(index, &kind, p)),
        )
        .child(
            text(url.to_string())
                .font(type_::CAPTION)
                .color(p.text_secondary)
                .truncate(),
        )
        .child(
            text(status_text)
                .key(format!("remote-status-{index}"))
                .font(type_::CAPTION)
                .color(p.text_secondary),
        );

    row()
        .key(format!("source-offline-{index}"))
        .gap(space::MD)
        .center_y()
        .padding(space::SM)
        .child(health_dot(index, false, p))
        .child(identity)
        .child(remote_reconnect_button(
            index,
            url,
            t!("settings.reconnect").to_string(),
            reconnecting,
            p,
        ))
        .child(remote_relogin_button(index, url, reconnecting, p))
        .child(remote_remove_button(index, url, p))
}

/// The localized notice for a remote whose index is another format version.
pub(crate) fn index_skew_text(skew: soul_player_host::IndexSkew) -> String {
    use soul_player_host::IndexSkew::{ServerNewer, ServerOlder, Unreadable};
    match skew {
        ServerOlder { server, ours } => {
            t!("settings.indexSkewServerOlder", server => server, ours => ours)
        }
        ServerNewer { server, ours } => {
            t!("settings.indexSkewServerNewer", server => server, ours => ours)
        }
        Unreadable => t!("settings.indexSkewUnreadable"),
    }
    .to_string()
}

/// Whether a connected remote's row should show the "update available" cue:
/// its live health just reported a higher `index_version` than the one
/// recorded the last time this remote's catalog was actually synced
/// (`s.remote_synced_index`, written by `record_synced_index` after a
/// connect/reconnect, never by the health poller, which only pings
/// `/v0/ping` and never re-syncs, so it must never feed this). No recorded
/// sync yet reads as "no update" rather than a false positive.
pub(crate) fn remote_update_available(s: &State, url: &str, health: &RemoteHealth) -> bool {
    let Some(live) = health.index_version else {
        return false;
    };
    s.remote_synced_index
        .get(url)
        .is_some_and(|&synced| live > synced)
}

/// A remote row's reconnect/sync action, fires `reconnect_remote_now`, the
/// shared silent-refresh + re-sync path an offline row's Reconnect button
/// and a connected row's "update available" Sync-now button both drive
/// (only `label` differs). While `reconnecting`, it switches to the
/// disabled/inert shape `remote_connect_button` uses, so a double press (or
/// the periodic poller bringing the remote back mid-attempt) can't start a
/// second reconnect for the same url.
pub(crate) fn remote_reconnect_button(
    index: usize,
    url: &str,
    label: String,
    reconnecting: bool,
    p: &Palette,
) -> El {
    let base = el()
        .key(format!("remote-reconnect-{index}"))
        .role("button")
        .label(label.clone())
        .focusable(!reconnecting)
        .padding(space::SNUG)
        .radius(radius::SM)
        .fill(p.muted)
        .child(text(label).font(type_::LABEL).color(if reconnecting {
            p.text_secondary
        } else {
            p.accent
        }));
    if reconnecting {
        base.opacity(fx::DISABLED)
    } else {
        let url = url.to_string();
        base.cursor(Cursor::Pointer)
            .on_press(move |st: &mut State| reconnect_remote_now(st, url.clone()))
    }
}

/// A remote row's Disconnect (remove) control, the remote counterpart of a
/// local row's ✕: same glyph, same keyed/focusable/labelled shape and
/// placement, but it fires `disconnect_remote_source` (which also drops the
/// config entry and the keychain refresh token, a local root has neither)
/// instead of `remove_folder`. Shared by a connected row and an offline row
/// alike: giving up on a remote should work regardless of its current
/// health.
pub(crate) fn remote_remove_button(index: usize, url: &str, p: &Palette) -> El {
    let url = url.to_string();
    el().key(format!("remote-remove-{index}"))
        .role("button")
        .label(t!("settings.disconnectSource").to_string())
        .focusable(true)
        .padding(space::SNUG)
        .radius(radius::SM)
        .fill(p.muted)
        .cursor(Cursor::Pointer)
        .child(text("✕").color(p.text_secondary))
        .on_press(move |st: &mut State| disconnect_remote_source(st, url.clone()))
}

/// An offline remote row's "Sign in again" action: when a silent Reconnect
/// can't recover the source because its stored refresh token is dead (revoked,
/// or orphaned by an unclean exit mid-rotation), this re-runs the full browser
/// login for the SAME url via [`crate::relogin_remote`], minting a fresh
/// credential in one click instead of forcing a remove + re-add. Disabled
/// (inert) while a reconnect/relogin is already in flight for this url,
/// mirroring [`remote_reconnect_button`].
pub(crate) fn remote_relogin_button(
    index: usize,
    url: &str,
    reconnecting: bool,
    p: &Palette,
) -> El {
    let label = t!("settings.remoteSignIn").to_string();
    let base = el()
        .key(format!("remote-relogin-{index}"))
        .role("button")
        .label(label.clone())
        .focusable(!reconnecting)
        .padding(space::SNUG)
        .radius(radius::SM)
        .fill(p.muted)
        .child(text(label).font(type_::LABEL).color(if reconnecting {
            p.text_secondary
        } else {
            p.accent
        }));
    if reconnecting {
        base.opacity(fx::DISABLED)
    } else {
        let url = url.to_string();
        base.cursor(Cursor::Pointer)
            .on_press(move |st: &mut State| crate::relogin_remote(st, url.clone()))
    }
}
