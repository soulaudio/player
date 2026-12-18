//! Snapshot scenes for headless e2e rendering (`--scene NAME`): each is a
//! named tweak to the initial State so `--snap` can capture a specific view.
//! Inert in normal use; only Rune's `--scene` tooling (and the tests) run them.
//! Extracted from main.rs to keep the entry file focused.

use super::*;

/// Snapshot scenes for headless e2e rendering (`--scene NAME`): each is a named
/// tweak to the initial state so `--snap` can capture a specific view. Inert in
/// normal use, only Rune's tooling `--scene` flag ever runs them.
pub(crate) fn scene_settings(s: &mut State) {
    s.route = Route::Settings;
}
/// Home with the window reported as maximized, so `--snap` can show the
/// title bar's RESTORE glyph (the state a screenshot otherwise can't reach:
/// headless runs have no window to maximize).
pub(crate) fn scene_maximized(s: &mut State) {
    s.maximized = true;
}
pub(crate) fn scene_home(s: &mut State) {
    s.route = Route::Home;
}
pub(crate) fn scene_settings_music(s: &mut State) {
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::MusicData;
}
/// Settings → Music with a LOCAL source mid-scan, so `--snap` + the a11y sweep cover the
/// per-source "Scanning…" line and its running count (the fix for each source showing its
/// own progress during scan/rescan, not just the global title-bar widget).
pub(crate) fn scene_settings_music_scanning(s: &mut State) {
    scene_settings_music(s);
    let root = std::path::PathBuf::from("D:\\Music");
    s.sources = vec![SourceStatus {
        path: root.clone(),
        enabled: true,
        available: true,
        track_count: 0,
        kind: SourceKind::Local { path: root.clone() },
        remote: None,
        index_skew: None,
    }];
    s.scanning_sources = vec![root];
    s.scan_progress = Some(ScanProgress {
        phase: soul_player_host::ScanPhase::Extracting,
        done: 312,
        total: 1024,
    });
}
pub(crate) fn scene_settings_keyboard(s: &mut State) {
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Keyboard;
}
pub(crate) fn scene_settings_audio(s: &mut State) {
    // Populate a live chain so the Signal-path card reads out (not "nothing playing").
    scene_signal_path(s);
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Audio;
}
/// Settings → Audio with the EQ enabled and a shaped curve, so `--snap` shows the
/// response-curve graph with its bands moved (not a flat line).
pub(crate) fn scene_settings_audio_eq(s: &mut State) {
    scene_settings_audio(s);
    // A gentle smiley: lift the lows (shelf) and highs (shelf), dip the mids.
    let mut bands = default_bands().to_vec();
    let gains = [6.0, 3.0, -2.0, -3.5, -2.5, 1.5, 4.0, 5.0];
    for (band, g) in bands.iter_mut().zip(gains) {
        band.gain_db = g;
    }
    // A 3-unit DSP chain so `--snap` shows the reorderable unit list; unit 0 (the
    // smile) is active.
    s.dsp_units = vec![
        DspUnit::Eq(EqUnit {
            bands,
            preamp_db: -2.0,
            enabled: true,
            auto_headroom: true,
            name: None,
        }),
        // A named unit so `--snap` shows the "<name> (EQ)" rename in a header.
        DspUnit::Eq(EqUnit {
            name: Some("Vocal clarity".into()),
            ..EqUnit::default()
        }),
        DspUnit::Eq(EqUnit {
            enabled: false,
            ..EqUnit::default()
        }),
    ];
    // Open unit 0's card (the smile) so `--snap` shows its response graph; the
    // other two stay collapsed to their header rows.
    s.dsp_expanded = vec![true, false, false];
    // Select a mid band (unit 0, band 4) so its per-band curve shows.
    s.eq_selected = Some((0, 4));
    // Arm unit 0's card (as clicking into it would), so `--snap` shows the armed state:
    // the accent outline + the lit pencil that mark a card whose nodes/values take the
    // wheel.
    s.dsp_active = Some(0);
    // A synthetic spectrum (pink-ish decline + a few bumps) so `--snap` shows the
    // analyzer behind the curve, there is no live audio in a headless snapshot.
    s.spectrum = (0..SPECTRUM_COLS)
        .map(|i| {
            let t = i as f32 / (SPECTRUM_COLS - 1) as f32;
            let tilt = -24.0 - 30.0 * t;
            let bump = |c: f32, w: f32, g: f32| g * (-(((t - c) / w).powi(2))).exp();
            // A deterministic jitter so the snapshot looks like a real (jagged)
            // analyzer rather than a smooth synthetic curve.
            let n = i as f32;
            let jitter = 3.0 * (n * 2.3).sin() + 2.0 * (n * 0.9 + 1.0).cos();
            tilt + bump(0.12, 0.05, 15.0) + bump(0.55, 0.09, 11.0) + bump(0.82, 0.04, 8.0) + jitter
        })
        .collect();
}
/// REPRO (bug: "weird triangles when the high end is fully 0"): a spectrum whose
/// high frequencies carry NO energy (the analyzer floors silent columns at
/// `FLOOR_DB`, ≈ −100 dBFS), with a FLAT EQ so the only thing on screen is the
/// spectrum render. Mimics a bass-heavy / band-limited track where everything
/// above a few kHz is silent.
pub(crate) fn scene_settings_audio_eq_silent_high(s: &mut State) {
    scene_settings_audio_eq(s);
    // The bug shows "when playing audio", i.e. with the live spectrum behind the
    // curve. A true `playing` flag keeps the scene-seeded spectrum through the
    // per-frame poll (which otherwise clears it when nothing is playing).
    s.playing = true;
    // Flat EQ, nothing selected, so the plot is purely the spectrum (no curve shape
    // to confuse the diagnosis).
    let bands = default_bands().to_vec();
    s.dsp_units = vec![DspUnit::Eq(EqUnit {
        bands,
        preamp_db: 0.0,
        enabled: true,
        auto_headroom: true,
        name: None,
    })];
    s.dsp_expanded = vec![true];
    s.eq_selected = None;
    s.dsp_active = Some(0);
    // Reuse the base scene's synthetic spectrum, then silence everything above ~2 kHz
    // down to the display floor: the "high end is fully 0" the report describes (a
    // bass-heavy / band-limited track). Flooring the base spectrum (rather than
    // generating a fresh one) keeps the content region identical to the working case,
    // so the silent high end is the only variable.
    let floor = soul_player_host::FLOOR_DB;
    let span = (s.spectrum.len().max(1) - 1) as f32;
    for (i, col) in s.spectrum.iter_mut().enumerate() {
        if i as f32 / span.max(1.0) >= 0.68 {
            *col = floor;
        }
    }
}
/// Like [`scene_settings_audio_eq`] but with the master enable OFF, so `--snap`
/// shows the dimmed-when-off card (only the On/Off toggle stays lit).
pub(crate) fn scene_settings_audio_eq_off(s: &mut State) {
    scene_settings_audio_eq(s);
    // Unit 0 (the open card) disabled, so its body dims under the lit header toggle.
    s.dsp_units[0].set_enabled(false);
    s.eq_selected = None;
    s.dsp_active = None; // an off card isn't armed for editing
}
pub(crate) fn scene_settings_about(s: &mut State) {
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::About;
}
/// Settings → Updates in each state the page can show.
pub(crate) fn scene_settings_updates(s: &mut State) {
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Updates;
    s.update.supported = true;
    s.update.status = updater::UpdateStatus::UpToDate;
    s.update.last_checked =
        std::time::Instant::now().checked_sub(std::time::Duration::from_secs(5 * 60));
}
pub(crate) fn scene_update_found() -> update::Found {
    update::Found {
        version: "0.4.2".into(),
        notes: Some(
            "New\n• Settings → Updates: check on a schedule, install on quit\nFixed\n• A crash when a cover file was unreadable\nFaster\n• Library scans".into(),
        ),
        switch_to_native: false,
    }
}
pub(crate) fn scene_settings_updates_available(s: &mut State) {
    scene_settings_updates(s);
    s.update.status = updater::UpdateStatus::Available(scene_update_found());
}
/// A download in flight: 18.4 of 43.2 MB at 2.6 MB/s.
pub(crate) fn scene_settings_updates_downloading(s: &mut State) {
    scene_settings_updates(s);
    s.update.status = updater::UpdateStatus::Downloading(scene_update_found());
    s.update.progress = Some(scene_download_progress(Some(43_200_000)));
}
/// A download's progress, 18.4 MB in after a steady 2.6 MB/s.
pub(crate) fn scene_download_progress(total: Option<u64>) -> updater::DownloadProgress {
    let t0 = std::time::Instant::now();
    let mut pr = updater::DownloadProgress::start(t0);
    for i in 1..=8_u64 {
        pr.update(
            update::Progress {
                done: 2_300_000 * i,
                total,
            },
            t0 + std::time::Duration::from_millis(885 * i),
        );
    }
    pr
}
pub(crate) fn scene_settings_updates_ready(s: &mut State) {
    scene_settings_updates(s);
    s.update.auto_install = true;
    s.update.status = updater::UpdateStatus::Ready(scene_update_found());
}
pub(crate) fn scene_settings_updates_failed(s: &mut State) {
    scene_settings_updates(s);
    s.update.status = updater::UpdateStatus::Failed(
        "Could not fetch a valid release JSON from the remote".into(),
    );
}
pub(crate) fn scene_settings_updates_off(s: &mut State) {
    scene_settings_updates(s);
    s.update.supported = false;
    s.update.status = updater::UpdateStatus::Idle;
    s.update.last_checked = None;
}
/// Settings → Appearance (the tab the sweep audits for theme + nav toggles).
pub(crate) fn scene_settings_appearance(s: &mut State) {
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Appearance;
}
/// Settings → Appearance with the theme editor open on a fresh draft, for
/// snapshotting and the a11y sweep of the editor's controls.
pub(crate) fn scene_settings_theme_editor(s: &mut State) {
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Appearance;
    open_theme_editor_new(s, true);
}
/// Settings → Music Data with the add-source menu open (its scrim makes the page
/// inert), for sweeping the modal's option buttons.
pub(crate) fn scene_add_source_open(s: &mut State) {
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::MusicData;
    s.open_dropdown = Some("add-source".to_string());
}
/// The track context menu (`views::track_menu`) open for the first library track, so the
/// a11y sweep audits its item rows (each a labelled, focusable button).
pub(crate) fn scene_track_menu(s: &mut State) {
    let Some(t) = s.library.first().cloned() else {
        return;
    };
    let album = t.album.as_deref().map(|n| AlbumRef {
        key: t.album_key,
        name: n.to_string(),
        album: t.album_ref,
    });
    let ids: std::rc::Rc<[u32]> = s.library.iter().map(|x| x.id).collect();
    views::track_menu::open_track_menu(
        s,
        views::track_menu::TrackMenu {
            anchor: views::track_menu::MenuAnchor::At(200.0, 200.0),
            target: views::track_menu::MenuTarget::Track {
                id: t.id,
                ids,
                start: 0,
                remote: t.remote_source.is_some(),
                artist: t.artist.as_deref().map(str::to_string),
                album,
                album_hidden: None,
            },
        },
    );
}
/// The "Move to Applications" prompt for an app run from its disk image.
pub(crate) fn scene_move_dialog(s: &mut State) {
    s.move_offer = Some(MoveOffer {
        bundle: PathBuf::from("/Volumes/Soul Audio Player/Soul Audio Player.app"),
        place: app_location::Place::DiskImage {
            mount: PathBuf::from("/Volumes/Soul Audio Player"),
        },
        error: None,
    });
}
/// The Intel build under Rosetta on Apple silicon: the switch prompt.
pub(crate) fn scene_rosetta_dialog(s: &mut State) {
    s.rosetta_offer = true;
}
/// Settings → Updates offering the switch to the Apple silicon build.
pub(crate) fn scene_settings_updates_native(s: &mut State) {
    scene_settings_updates(s);
    s.update.status = updater::UpdateStatus::Available(update::Found {
        version: env!("CARGO_PKG_VERSION").into(),
        notes: None,
        switch_to_native: true,
    });
}
/// Settings → About with the uninstall confirmation open.
pub(crate) fn scene_uninstall_dialog(s: &mut State) {
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::About;
    s.uninstall_confirm = true;
}
/// The crash-report dialog shown after a crashed session.
pub(crate) fn scene_crash_dialog(s: &mut State) {
    s.crashed_last_session = true;
}
/// Both notification toasts at once (minimized-to-tray + an available update), so `--snap`
/// captures the bottom-right `views::toast` stack and the a11y sweep checks its controls.
pub(crate) fn scene_toasts(s: &mut State) {
    // Include the "can't play that track" card (the longest, Unsupported variant) so --snap
    // and the a11y sweep cover its wording/overflow and labeled dismiss, alongside the tray
    // and update toasts.
    s.playback_notice = Some(crate::PlaybackNotice::Unsupported);
    s.tray_hint_pending = true;
    s.update.supported = true;
    s.update.status = updater::UpdateStatus::Available(scene_update_found());
    // Two tracks needing review so the universal "N tracks need metadata" toast
    // joins the stack (its gates: no scan, Manager closed, not dismissed).
    s.library = vec![
        soul_player_host::TrackView::default(),
        soul_player_host::TrackView::default(),
    ];
}

/// Music Data with tracks needing review, so `--snap` + the a11y sweep cover the
/// "N tracks need metadata" warning card and its "Review" button at the top of
/// the pane (the actionable in-settings surface for the Metadata Manager).
pub(crate) fn scene_settings_music_review(s: &mut State) {
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::MusicData;
    s.library = vec![
        soul_player_host::TrackView::default(),
        soul_player_host::TrackView::default(),
        soul_player_host::TrackView::default(),
    ];
}
/// German settings scenes: the longest-label locale we ship, for catching text
/// overflow in `--snap`. `apply_locale` (not `set_locale_pref`) so the snapshot
/// never writes the user's persisted language.
/// Music Data with a skip report: the Sources card after a scan that passed over
/// files it could not import. A dedicated scene because the notice only ever
/// exists transiently (it is cleared by the next refresh), so there is otherwise
/// no way to snapshot the wording or catch it overflowing its card.
pub(crate) fn scene_settings_music_skips(s: &mut State) {
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::MusicData;
    s.skip_notice = Some((
        PathBuf::from("/music/Bootlegs"),
        vec![
            SkippedGroup {
                extension: "aac".into(),
                reason: soul_player_host::SkipReason::DecoderDisabled,
                count: 2,
            },
            SkippedGroup {
                extension: "wma".into(),
                reason: soul_player_host::SkipReason::UnsupportedFormat,
                count: 1,
            },
        ],
    ));
}

/// A few vanished tracks across two albums, for the Missing files scenes (a scene
/// host runs no scan, so the ghosts are seeded directly).
pub(crate) fn scene_missing_ghosts() -> Vec<soul_player_host::GhostView> {
    use soul_player_host::{GhostReason, GhostView};
    let g = |uid: u32,
             album_uid: u32,
             artist: &str,
             album: &str,
             title: &str,
             path: &str,
             since: u32| GhostView {
        root: PathBuf::from("/music"),
        source_uid: 0x00C0_FFEE_0000_0001_u64,
        uid,
        album_uid,
        title: title.to_string(),
        artist: artist.to_string(),
        album: album.to_string(),
        last_path: PathBuf::from(path),
        missing_since_s: since,
        reason: GhostReason::Missing,
    };
    vec![
        g(
            1,
            10,
            "Miles Davis",
            "Kind of Blue",
            "So What",
            "/music/Kind of Blue/01.flac",
            1_700_000_000,
        ),
        g(
            2,
            10,
            "Miles Davis",
            "Kind of Blue",
            "Freddie Freeloader",
            "/music/Kind of Blue/02.flac",
            1_700_000_000,
        ),
        g(
            3,
            20,
            "Nina Simone",
            "Pastel Blues",
            "Sinnerman",
            "/music/Pastel Blues/05.flac",
            1_710_000_000,
        ),
    ]
}

/// The Missing files review sub-view, listing two albums of vanished tracks with
/// their Locate / Forget controls.
pub(crate) fn scene_settings_missing_files(s: &mut State) {
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::MusicData;
    s.missing = missing::MissingFilesModel::from_ghosts(scene_missing_ghosts());
    s.settings_missing_open = true;
}

/// The Missing files sub-view with nothing missing: its empty state.
pub(crate) fn scene_settings_missing_files_empty(s: &mut State) {
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::MusicData;
    s.missing = missing::MissingFilesModel::default();
    s.settings_missing_open = true;
}

/// A playlist whose one entry points at a file no library resolves, so it renders
/// greyed as a missing entry.
pub(crate) fn scene_playlist_with_missing_entry(s: &mut State) {
    s.playlists = playlists::PlaylistStore::in_memory(vec![(
        "Haunted",
        vec![playlists::PlaylistEntry {
            locator: soul_player_host::TrackLocator::Local {
                path: "/music/gone/ghost.flac".to_string(),
            },
            snapshot: soul_player_host::TrackSnapshot {
                title: "Ghost Track".to_string(),
                artist: "The Departed".to_string(),
                album: "Vanished".to_string(),
                duration_secs: 212,
                track_no: None,
                disc_no: None,
            },
            mbid: None,
            track_ref: None,
            audio_key: None,
        }],
    )]);
    s.route = Route::Playlist;
    s.open_playlist = Some(s.playlists.list()[0].id);
}

pub(crate) fn scene_settings_music_de(s: &mut State) {
    apply_locale("de");
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::MusicData;
}
pub(crate) fn scene_settings_audio_de(s: &mut State) {
    apply_locale("de");
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Audio;
}
pub(crate) fn scene_settings_appearance_de(s: &mut State) {
    apply_locale("de");
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Appearance;
}
/// The theme editor in German, for checking the longer labels do not overflow.
pub(crate) fn scene_settings_theme_editor_de(s: &mut State) {
    apply_locale("de");
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Appearance;
    open_theme_editor_new(s, true);
}
/// The theme editor with the colour picker open on a token (foreground), so the
/// a11y sweep audits the saturation/value field, hue bar, hex entry, and the
/// live contrast rows, and `--snap` can show the picker.
pub(crate) fn scene_settings_theme_picker(s: &mut State) {
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Appearance;
    open_theme_editor_new(s, true);
    theme_edit_token_start(s, 1); // foreground: has two critical contrast pairs
}
/// Appearance with the language dropdown open, for snapshotting the themed panel.
pub(crate) fn scene_settings_lang_open(s: &mut State) {
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Appearance;
    s.open_dropdown = Some("lang-picker".to_string());
}
/// Same, forced to the light (Day) palette, for a theme-robustness snapshot.
pub(crate) fn scene_settings_lang_open_light(s: &mut State) {
    s.active_theme = "day".to_string();
    scene_settings_lang_open(s);
}
/// Same, in German: confirms the panel's localized "System" + native names.
pub(crate) fn scene_settings_lang_open_de(s: &mut State) {
    apply_locale("de");
    s.active_theme = "night".to_string();
    scene_settings_lang_open(s);
}
pub(crate) fn scene_albums(s: &mut State) {
    s.route = Route::Albums;
}
pub(crate) fn scene_artists(s: &mut State) {
    s.route = Route::Artists;
}
pub(crate) fn scene_genres(s: &mut State) {
    s.route = Route::Genres;
}
/// The Metadata Manager review page ("Fix Tags") over a small library with a
/// couple of path-inferred fields, so `--snap` and the a11y sweep cover the
/// "Fix Tags" modal: its preview grid, row checkboxes, field cells, and the
/// folder/album group header. Seeds the library directly and opens the modal
/// (`show` rebuilds the session).
pub(crate) fn scene_metadata(s: &mut State) {
    use soul_player_host::{TrackView, field_bits as fb};
    use std::sync::Arc;
    fn mk(
        audio_key: u64,
        title: &str,
        artist: Option<&str>,
        album: Option<&str>,
        inferred: u16,
        confidence: u16,
    ) -> TrackView {
        TrackView {
            audio_key,
            title: Some(title.into()),
            artist: artist.map(Arc::from),
            album: album.map(Arc::from),
            inferred,
            confidence,
            ..Default::default()
        }
    }
    // Confidence packs `level` (1=Low, 2=Med, 3=High) into the 2-bit slot at
    // `2 * trailing_zeros(bit)` (see `metadata_manager::Conf`). Take the field
    // bit itself so the slot can never be mismatched.
    let cf = |bit: u16, level: u16| level << (2 * bit.trailing_zeros());
    // Long, abstract names (never real, per the fixture rule) so `--snap` exercises
    // cell truncation/overflow the way a real library's long titles do, not the
    // artificially short "Track One" placeholders a layout bug can hide behind.
    let long_album = "The Extended Remastered Anniversary Collection, Volume One (Deluxe)";
    let long_artist = "Artist One and the Rather Long-Named Orchestral Ensemble";
    s.library = vec![
        // Album One: title + track inferred, so each row carries the expander.
        mk(
            201,
            "A Deliberately Long Track Title That Should Test Horizontal Cell Overflow",
            Some(long_artist),
            Some(long_album),
            fb::TITLE | fb::TRACK,
            cf(fb::TITLE, 3) | cf(fb::TRACK, 3),
        ),
        mk(
            202,
            "Second Movement (Alternate Take, Previously Unreleased Bonus Version)",
            Some(long_artist),
            Some(long_album),
            fb::TITLE | fb::TRACK,
            cf(fb::TITLE, 3) | cf(fb::TRACK, 2),
        ),
        mk(
            203,
            "Third",
            Some(long_artist),
            Some(long_album),
            fb::TITLE | fb::TRACK,
            cf(fb::TITLE, 2) | cf(fb::TRACK, 3),
        ),
        // Album Two: title + artist inferred (a compilation-style folder).
        mk(
            301,
            "Track Four",
            Some("Artist Two With a Fairly Long Compilation-Credit Name"),
            Some("Compilation Two: Songs Collected From Various Long-Named Sessions"),
            fb::TITLE | fb::ARTIST,
            cf(fb::TITLE, 3) | cf(fb::ARTIST, 2),
        ),
        mk(
            302,
            "Track Five",
            Some("Artist Three and Assorted Collaborators"),
            Some("Compilation Two: Songs Collected From Various Long-Named Sessions"),
            fb::TITLE | fb::ARTIST,
            cf(fb::TITLE, 2) | cf(fb::ARTIST, 1),
        ),
        // A richly-inferred row (expanded below) exercising the extra-field rows.
        TrackView {
            audio_key: 303,
            title: Some("Track Six With a Full Set of Extra Inferred Fields Below".into()),
            artist: Some(Arc::from("Artist Four")),
            album: Some(Arc::from(
                "Compilation Two: Songs Collected From Various Long-Named Sessions",
            )),
            album_artist: Some(Arc::from("A Long Album-Artist Credit Spanning Many Words")),
            disc_no: 1,
            original_date: 1987 << 9,
            composer: Some("Johann Sebastian Bach; Glenn Gould".into()),
            comment: Some("Remastered from the original analog tapes, 2019".into()),
            inferred: fb::TITLE | fb::ARTIST | fb::YEAR | fb::ALBUM_ARTIST | fb::DISC,
            confidence: cf(fb::TITLE, 3)
                | cf(fb::ARTIST, 3)
                | cf(fb::YEAR, 2)
                | cf(fb::ALBUM_ARTIST, 2)
                | cf(fb::DISC, 1),
            ..Default::default()
        },
        // A track with nothing inferred and a blank artist/album (needs manual
        // attention), so the grid shows a no-guess candidate too.
        mk(401, "Untitled", None, None, 0, 0),
    ];
    // Real path-inference always extracts a value with the field, so give each
    // track-inferred row a track number (1, 2, 3) rather than leaving the guess
    // value empty (which would read as a meaningless "(none)" in review).
    for (i, t) in s.library.iter_mut().enumerate() {
        if t.inferred & fb::TRACK != 0 {
            t.track_no = (i as u16 % 3) + 1;
        }
    }
    s.metadata_mgr.show(&s.library);
    // Open one row's expander so the snapshot + a11y sweep cover the extra-field rows.
    s.metadata_mgr.toggle_expanded(303);
}

/// Fix Tags with nothing to review (a fully-tagged library), so `--snap` + the
/// a11y sweep cover the empty state (`metadata.empty`).
pub(crate) fn scene_metadata_empty(s: &mut State) {
    use soul_player_host::TrackView;
    use std::sync::Arc;
    s.library = vec![TrackView {
        audio_key: 1,
        title: Some("A Fully Tagged Track".into()),
        artist: Some(Arc::from("A Tagged Artist")),
        album: Some(Arc::from("A Tagged Album")),
        inferred: 0,
        confidence: 0,
        ..Default::default()
    }];
    s.metadata_mgr.show(&s.library);
}

/// Fix Tags whose search matches nothing, so `--snap` covers the no-results
/// state (`metadata.noMatch`), distinct from the nothing-to-review empty state.
pub(crate) fn scene_metadata_search_empty(s: &mut State) {
    scene_metadata(s);
    s.metadata_search = rune::TextEdit::new("zzzz-no-such-track");
}

/// Fix Tags in German, the longest-label locale we ship, to catch toolbar /
/// bulk-button / column-header text overflowing in a non-English UI.
pub(crate) fn scene_metadata_de(s: &mut State) {
    apply_locale("de");
    scene_metadata(s);
}

/// Fix Tags in Spanish, Chinese, Czech, Japanese: the remaining shipped locales,
/// so `--snap` can confirm each renders (CJK glyphs included) without overflow.
pub(crate) fn scene_metadata_es(s: &mut State) {
    apply_locale("es");
    scene_metadata(s);
}
pub(crate) fn scene_metadata_zh(s: &mut State) {
    apply_locale("zh");
    scene_metadata(s);
}
pub(crate) fn scene_metadata_cs(s: &mut State) {
    apply_locale("cs");
    scene_metadata(s);
}
pub(crate) fn scene_metadata_ja(s: &mut State) {
    apply_locale("ja");
    scene_metadata(s);
}

/// Fix Tags on the "All tracks" tab (the free-form editor over the whole
/// library), for `--snap` + the all-locale overflow sweep.
pub(crate) fn scene_metadata_all(s: &mut State) {
    scene_metadata(s);
    s.metadata_mgr
        .set_mode(crate::metadata_manager::MetadataMode::AllTracks);
}

/// All tracks with two rows ticked, so `--snap` shows the bulk "Set field" bar.
pub(crate) fn scene_metadata_bulk(s: &mut State) {
    scene_metadata_all(s);
    // Disjoint field borrows: the loop reads `s.library` while mutating
    // `s.metadata_mgr`, so no intermediate collect is needed.
    for t in s.library.iter().take(2) {
        s.metadata_mgr.toggle_selected(t.audio_key);
    }
}

/// All-tracks with the first track expanded and its genre multi-select popover
/// open, so `--snap` shows the searchable dropdown (options + checkmarks).
pub(crate) fn scene_metadata_genre(s: &mut State) {
    scene_metadata_all(s);
    if let Some(key) = s.library.first().map(|t| t.audio_key) {
        s.metadata_mgr.expanded.insert(key);
        s.open_dropdown = Some(format!("meta-genre-{key}"));
    }
}

/// Seed a synthetic library for `--snap` grid/zoom validation: 20 distinct albums
/// across 8 artists and 6 genres, enough to fill and scroll the grid. Covers
/// resolve to the music-note placeholder (no real files in a headless snapshot).
pub(crate) fn seed_demo_library(s: &mut State) {
    const ARTISTS: &[&str] = &[
        "Aurora Fields",
        "Beacon",
        "Cobalt Trio",
        "Dust & Echo",
        "Elian Vos",
        "Fenwick",
        "Glass Harbor",
        "Halcyon",
    ];
    const GENRES: &[&str] = &[
        "Ambient",
        "Classical",
        "Electronic",
        "Folk",
        "Jazz",
        "Hip-Hop",
    ];
    const TITLES: &[&str] = &["Nightfall", "Open Skies", "Reverie", "Lantern", "Meridian"];
    let mut lib = Vec::new();
    let mut id = 1u32;
    for a in 0..20u32 {
        let artist = ARTISTS[a as usize % ARTISTS.len()];
        let genre = GENRES[a as usize % GENRES.len()];
        let album = format!("{} {:02}", TITLES[a as usize % TITLES.len()], a + 1);
        for t in 1..=4u32 {
            lib.push(soul_player_host::TrackView {
                id,
                title: Some(format!("Track {t}")),
                artist: Some(artist.into()),
                album: Some(album.as_str().into()),
                genre: Some(genre.into()),
                duration_secs: f64::from(120 + id % 180),
                remote_source: None,
                original_date: 0,
                release_date: 0,
                loudness: None,
                format: None,
                album_key: a + 1,
                ..Default::default()
            });
            id += 1;
        }
    }
    s.library = lib;
}
/// The Albums grid, seeded + at 100 % zoom (for `--snap` size/zoom validation).
pub(crate) fn scene_grid(s: &mut State) {
    seed_demo_library(s);
    s.route = Route::Albums;
}
/// Like [`seed_demo_library`] but with album titles of deliberately mixed length,
/// some one word, some long enough to wrap to two lines, to eyeball the grid
/// caption layout (a short title keeps its artist tucked right beneath it; long
/// titles wrap and every tile stays the same height).
pub(crate) fn seed_demo_library_mixed(s: &mut State) {
    const ARTISTS: &[&str] = &[
        "Aurora Fields",
        "Beacon",
        "Cobalt Trio",
        "Dust & Echo",
        "Elian Vos",
        "Fenwick",
        "Glass Harbor",
        "Halcyon",
    ];
    const ALBUMS: &[&str] = &[
        "Dusk",
        "An Evening with the Chamber Orchestra",
        "Reverie",
        "Songs for a Long and Quiet Winter",
        "Lantern",
        "Open Skies",
        "The Cartography of Forgotten Coastlines",
        "Ivy",
        "Meridian",
        "A Postcard from the Edge of the Known Map",
        "Nocturne",
        "Hymns for Early Risers and Restless Night Owls",
        "Tidewater",
        "Field Recordings from an Abandoned Greenhouse",
        "Ember",
        "Halcyon Days",
    ];
    let mut lib = Vec::new();
    let mut id = 1u32;
    for (a, album) in ALBUMS.iter().enumerate() {
        let artist = ARTISTS[a % ARTISTS.len()];
        for t in 1..=4u32 {
            lib.push(soul_player_host::TrackView {
                id,
                title: Some(format!("Track {t}")),
                artist: Some(artist.into()),
                album: Some((*album).into()),
                genre: Some("Ambient".into()),
                duration_secs: 180.0,
                album_key: (a as u32) + 1,
                ..Default::default()
            });
            id += 1;
        }
    }
    s.library = lib;
}
/// The Albums grid with mixed-length titles, for eyeballing the caption layout.
/// `--snap` only.
pub(crate) fn scene_albums_mixed(s: &mut State) {
    seed_demo_library_mixed(s);
    s.route = Route::Albums;
}
/// Albums with the genre Filters panel OPEN over a library spanning MANY genres, so
/// `--snap` (and `genre_filter_chips_wrap_and_stay_visible_on_desktop_and_mobile`) can
/// validate the chip row's wrap + padding + width at desktop and mobile widths.
pub(crate) fn scene_albums_filters(s: &mut State) {
    const MANY_GENRES: &[&str] = &[
        "Ambient",
        "Classical",
        "Electronic",
        "Folk",
        "Jazz",
        "Hip-Hop",
        "Rock",
        "Pop",
        "Metal",
        "Blues",
        "Country",
        "Reggae",
        "Soul",
        "Funk",
        "Disco",
        "Techno",
        "House",
        "Drum & Bass",
        "Experimental",
        "Post-Rock",
        "Shoegaze",
        "Synthwave",
        "Trip-Hop",
        "Downtempo",
    ];
    let mut lib = Vec::new();
    let mut id = 1u32;
    for (a, genre) in MANY_GENRES.iter().enumerate() {
        for t in 1..=2u32 {
            lib.push(soul_player_host::TrackView {
                id,
                title: Some(format!("Track {t}")),
                artist: Some(format!("Artist {:02}", a + 1).into()),
                album: Some(format!("Album {:02}", a + 1).into()),
                genre: Some((*genre).into()),
                duration_secs: 180.0,
                album_key: (a as u32) + 1,
                ..Default::default()
            });
            id += 1;
        }
    }
    s.library = lib;
    s.route = Route::Albums;
    s.albums_filters_open = true;
    s.mobile_show_content = true; // show the Albums content (not the menu) on mobile
}
/// The seeded Albums grid with playback running: a track part-way through, a
/// populated Up Next, and the transport lit. The app at rest shows an empty
/// queue and "Nothing playing", which is the one state nobody uses it in, so
/// this is what the README screenshot captures.
pub(crate) fn scene_grid_playing(s: &mut State) {
    scene_grid(s);
    scene_queue(s);
    // Short enough that the sidebar list ends on a whole row instead of a
    // half-cut one: a screenshot should not look like it was taken mid-scroll.
    s.context_ids.truncate(3);
    s.position_secs = 71.0;
    s.duration_secs = 214.0;
}
pub(crate) fn scene_grid_z150(s: &mut State) {
    scene_grid(s);
    s.ui_zoom = 1.5;
}
pub(crate) fn scene_grid_z200(s: &mut State) {
    scene_grid(s);
    s.ui_zoom = 2.0;
}
/// Albums at 150 %/200 % zoom over the *loaded* library (no seed): pair with
/// `SOUL_AUDIO_PLAYER_FOLDER=<dir>` to snapshot real covers under zoom.
pub(crate) fn scene_albums_z150(s: &mut State) {
    s.route = Route::Albums;
    s.ui_zoom = 1.5;
}
pub(crate) fn scene_albums_z200(s: &mut State) {
    s.route = Route::Albums;
    s.ui_zoom = 2.0;
}
/// Seeded Artists browse (circular cards), for `--snap` validation.
pub(crate) fn scene_demo_artists(s: &mut State) {
    seed_demo_library(s);
    s.route = Route::Artists;
}
/// Seeded Artist detail (circular hero + Top Songs + Discography), the first
/// seeded artist has three albums, so the Discography grid is populated.
pub(crate) fn scene_demo_artist(s: &mut State) {
    seed_demo_library(s);
    s.route = Route::Artist;
    s.open_artist = s
        .library
        .first()
        .and_then(|t| t.artist.as_deref().map(str::to_string));
}
/// Same, at 150 % zoom, checks the content-pane zoom on a non-grid detail page.
pub(crate) fn scene_demo_artist_z150(s: &mut State) {
    scene_demo_artist(s);
    s.ui_zoom = 1.5;
}
/// Seeded Genre detail (icon-tile hero + track list), for `--snap` validation.
pub(crate) fn scene_demo_genre(s: &mut State) {
    seed_demo_library(s);
    s.route = Route::Genre;
    s.open_genre = s
        .library
        .first()
        .and_then(|t| t.genre.as_deref().map(str::to_string));
}
/// Seeded Artist detail with the Discography in LIST mode (the row view), so
/// `--snap` can validate the grid/list toggle's compact-row layout, the lit
/// list icon and each album as a cover thumb + "{n} tracks · {duration}".
pub(crate) fn scene_demo_artist_list(s: &mut State) {
    scene_demo_artist(s);
    s.discography_list = true;
}
/// Seeded Genre detail with an active in-page search ("lantern" matches only the
/// "Lantern 19" album's tracks within the Ambient genre), so `--snap` can
/// validate the filter narrowing the list while the header counts stay unfiltered.
pub(crate) fn scene_demo_genre_search(s: &mut State) {
    scene_demo_genre(s);
    s.genre_detail_search = rune::TextEdit::new("lantern");
}
// Mobile (narrow-window, content-pane-showing) variants of the detail pages and
// Settings, so `--snap --size 420x820` renders the responsive content pane rather
// than the menu. Pair each with a narrow `--size`.
pub(crate) fn scene_m_genre(s: &mut State) {
    scene_demo_genre(s);
    s.mobile_show_content = true;
}
pub(crate) fn scene_m_artist(s: &mut State) {
    scene_demo_artist(s);
    s.mobile_show_content = true;
}
pub(crate) fn scene_m_settings(s: &mut State) {
    scene_settings(s);
    s.mobile_show_content = true;
}
pub(crate) fn scene_m_settings_audio(s: &mut State) {
    scene_settings_audio(s);
    s.mobile_show_content = true;
}
pub(crate) fn scene_m_settings_data(s: &mut State) {
    scene_settings_music(s);
    s.mobile_show_content = true;
}
pub(crate) fn scene_m_settings_eq(s: &mut State) {
    scene_settings_audio_eq(s);
    s.mobile_show_content = true;
}
pub(crate) fn scene_m_playlist(s: &mut State) {
    scene_playlist_detail(s);
    s.mobile_show_content = true;
}
/// Mobile content with a scan running AND an enabled remote source, so `--snap`
/// shows the title bar carrying the back + title alongside the trailing scan and
/// cloud (remote-health) widgets at a narrow width.
pub(crate) fn scene_m_scan(s: &mut State) {
    scene_demo_genre(s);
    s.mobile_show_content = true;
    s.scan_progress = Some(ScanProgress {
        phase: soul_player_host::ScanPhase::Extracting,
        done: 1024,
        total: 1210,
    });
    s.sources.push(SourceStatus {
        path: std::path::PathBuf::from("http://cloud.test"),
        enabled: true,
        available: true,
        track_count: 7,
        kind: SourceKind::Remote {
            url: "http://cloud.test".to_string(),
        },
        remote: Some(soul_player_host::RemoteHealth {
            online: true,
            latency_ms: Some(42),
            server_version: Some("0.9.0".to_string()),
            index_version: Some(3),
            last_checked_unix: None,
        }),
        index_skew: None,
    });
}
pub(crate) fn scene_artist_detail(s: &mut State) {
    s.route = Route::Artist;
    s.open_artist = s
        .library
        .first()
        .and_then(|t| t.artist.as_deref().map(str::to_string));
    s.now_playing_id = s.library.first().map(|t| t.id);
    s.playing = true;
}
pub(crate) fn scene_album_detail(s: &mut State) {
    s.route = Route::Album;
    s.open_album = s.library.first().and_then(|t| {
        t.album.as_deref().map(|n| AlbumRef {
            key: t.album_key,
            name: n.to_string(),
            album: t.album_ref,
        })
    });
    s.now_playing_id = s.library.first().map(|t| t.id);
    s.playing = true;
    // Prewarm the hero cover so `--snap` captures the real cover, not the decoding
    // placeholder. A `--scene` runs in `into_parts` BEFORE `runtime_for` calls
    // `setup_art` (which wires the cache + builds its `MediaStore`), so wire + rebind
    // here (mirrors `scene_album_scans`), then schedule the `TrackCover` request the
    // hero itself uses, pump the pool via `settle`, and block on the decoded texture.
    if let Some(id) = s.now_playing_id {
        s.media.wire(std::sync::Arc::new(|| {}));
        s.media.rebind_library(&s.host);
        // Warm the EXACT request the hero issues: `cover()` builds
        // `DisplaySize { px: DETAIL_COVER, scale }` and the snap renders at --scale 2,
        // so a mismatched px here lands in a different cache bucket and the hero stays
        // on its placeholder. settle() pumps the pool and land() records art presence.
        let want = media::DisplaySize {
            px: views::detail_page::DETAIL_COVER,
            scale: 2.0,
        };
        let req = soul_player_host::media::MediaRequest::TrackCover(id);
        let _ = s.media.image(req.clone(), want);
        s.media.settle();
        if let Some(img) = s.media.image(req, want).full {
            let _ = img.wait(); // headless: block until decoded so --snap sees pixels
        }
    }
}
/// The full-screen cover viewer open over an album, so `--snap` captures the lightbox and
/// the a11y sweep checks it (its backdrop + image panel).
pub(crate) fn scene_cover_viewer(s: &mut State) {
    scene_album_detail(s);
    s.cover_viewer = s
        .library
        .first()
        .map(|t| views::detail_page::HeroArt::Cover {
            id: t.id,
            circular: false,
        });
}
/// Headless `--scene` helper: schedule one album scan's texture through the media cache and block
/// (pumping the decode pool via `settle`) until it lands, so `--snap` captures real pixels instead
/// of the decoding placeholder. A scene runs in `into_parts` BEFORE `runtime_for` calls
/// `setup_art`, so the cache has no `AppHandle` to pump the pool and must drive `settle` itself; a
/// later `setup_art` only swaps the `ImageCache`, and the already-decoded `Image` handles survive.
/// The cache must already be `wire`d by the caller.
pub(crate) fn warm_scan_for_scene(
    s: &State,
    album: AlbumUidRef,
    item: &scans::ScanItem,
    want: media::DisplaySize,
) {
    let _ = s.media.scan_image(item, album, want); // schedule the decode
    // A single `settle()` bails after ~15ms of quiet pumps, which is SHORTER than a big scan's
    // decode (e.g. a 15 MB 3000x3000 PNG), so it can return before the in-flight decode lands and
    // the thumb would snapshot blank. Pump in a loop until THIS scan's texture is resident (or a
    // real deadline), so a slow scan still warms before --snap. (The test-only
    // `settle_until_warmed` does the same, but scenes compile into the bin and cannot call it.)
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        s.media.settle();
        if s.media.scan_image(item, album, want).full.is_some()
            || std::time::Instant::now() >= deadline
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    if let Some(img) = s.media.scan_image(item, album, want).full {
        let _ = img.wait(); // headless: block until decoded so --snap sees pixels
    }
}

/// The album detail page of the first loaded album that has image scans, with its
/// thumbnail grid pre-warmed so `--snap` captures real textures (not placeholders). A headless
/// scene has no `app_handle`, so the decodes run on the pool and `warm_scan_for_scene` blocks on
/// `settle` + `Image::wait` until each thumb is ready. Pair with
/// `SOUL_AUDIO_PLAYER_FOLDER=<an album dir with side images>`.
pub(crate) fn scene_album_scans(s: &mut State) {
    s.route = Route::Album;
    // The RICHEST album by scan count (the one whose side-file listing has the most image
    // scans): the fullest gallery best showcases the grid. With the demo library's single
    // scans-bearing album this is that album; against a real multi-album library it picks the
    // album with the biggest booklet (e.g. a multi-disc OST), not merely the first one found.
    let mut best: Option<(AlbumUidRef, usize)> = None;
    let mut seen = std::collections::HashSet::new();
    for a in s.library.iter().filter_map(|t| t.album_ref) {
        if !seen.insert((a.source_uid, a.album_uid)) {
            continue;
        }
        if let Some(m) = s.scan_model(&a) {
            let n = m.items.len();
            if best.is_none_or(|(_, bn)| n > bn) {
                best = Some((a, n));
            }
        }
    }
    let album = best.map(|(a, _)| a);
    if let Some(a) = album {
        let name = s
            .library
            .iter()
            .find(|t| t.album_ref == Some(a))
            .and_then(|t| t.album.clone())
            .map_or_else(|| "Album".to_string(), |n| n.to_string());
        s.open_album = Some(AlbumRef {
            key: 0,
            name,
            album: Some(a),
        });
        if let Some(model) = s.scan_model(&a) {
            // Wire + rebind the media wrapper BEFORE prewarming: a `--scene` runs in `into_parts`
            // BEFORE `runtime_for` calls `setup_art` (which normally wires it) and before any
            // `reapply_sort` (which normally builds its `MediaStore`), so without this the wrapper
            // is unwired and store-less, `finish` drops every decode, and the snapshot lands on
            // muted placeholders. A no-op waker is enough headless; the later `setup_art` re-wire
            // only swaps the `ImageCache`, and the already-decoded `Image` handles survive it.
            s.media.wire(std::sync::Arc::new(|| {}));
            s.media.rebind_library(&s.host);
            // Seed the render-only grid's pane width to the snapshot `--size` (1100), so the
            // first laid-out frame already sizes the cells for the captured width; the second
            // frame's measured content width then confirms it.
            s.content_pane_w_px.set(1100.0);
            for it in &model.items {
                warm_scan_for_scene(
                    s,
                    a,
                    it,
                    media::DisplaySize {
                        px: 176.0,
                        scale: 2.0,
                    },
                );
            }
        }
    }
}
/// The album Scans gallery with the fullscreen viewer open on the first scan, its full-size
/// texture decoded headless (via `Image::wait`) so `--snap` captures the real image and not a
/// placeholder.
pub(crate) fn scene_album_scans_viewer(s: &mut State) {
    scene_album_scans(s); // open the album, wire the cache, warm the thumbs
    if let Some(a) = s.open_album.as_ref().and_then(|x| x.album) {
        open_scans_viewer(s, a, 0);
        if let Some(model) = s.scan_model(&a)
            && let Some(item) = model.items.first()
        {
            warm_scan_for_scene(
                s,
                a,
                item,
                media::DisplaySize {
                    px: 2048.0,
                    scale: 2.0,
                },
            );
        }
    }
}
/// The fullscreen viewer stepped one page on (the keyboard's Right / the Next button): the same
/// viewer as [`scene_album_scans_viewer`] but on the SECOND scan, its full-size texture decoded
/// headless so `--snap` shows the stepped page (caption `2 / N`, Previous now enabled).
pub(crate) fn scene_album_scans_viewer_next(s: &mut State) {
    scene_album_scans_viewer(s); // open the viewer on the first scan, cache wired + warmed
    if let Some(a) = s.scans_viewer.map(|v| v.album) {
        if let Some(vv) = s.scans_viewer.as_mut() {
            vv.cur = 1; // the step a Right key / Next press lands on
        }
        if let Some(model) = s.scan_model(&a)
            && let Some(item) = model.items.get(1)
        {
            warm_scan_for_scene(
                s,
                a,
                item,
                media::DisplaySize {
                    px: 2048.0,
                    scale: 2.0,
                },
            );
        }
    }
}
pub(crate) fn scene_search(s: &mut State) {
    s.library_search = rune::TextEdit::new("aria");
}
pub(crate) fn scene_no_match(s: &mut State) {
    s.library_search = rune::TextEdit::new("zzz-no-such-track");
}
pub(crate) fn scene_collapsed(s: &mut State) {
    s.sidebar_collapsed = true;
}
/// A drill-in route (Settings, which shows the title-bar back arrow) with the
/// sidebar collapsed: the band then reaches the window's leading edge, where
/// macOS draws its traffic lights. Pair with `--chrome` to check the arrow clears
/// them (see `views::titlebar::traffic_light_clearance`).
pub(crate) fn scene_collapsed_detail(s: &mut State) {
    s.sidebar_collapsed = true;
    s.route = Route::Settings;
}
/// The mobile content view (narrow window + a nav tap taken): the track list
/// full-width under the back bar. Pair with `--size 460x720` to see it; the
/// bare narrow window (no scene) shows the mobile menu.
pub(crate) fn scene_mobile_content(s: &mut State) {
    s.route = Route::Library;
    s.mobile_show_content = true;
}
/// Seed a populated banded queue from the loaded library so `--snap` can capture
/// the "Up Next" sidebar (which is empty until playback otherwise).
pub(crate) fn scene_queue(s: &mut State) {
    let ids: Vec<u32> = s.library.iter().take(9).map(|t| t.id).collect();
    if let Some(&first) = ids.first() {
        s.now_playing_id = Some(first);
        s.playing = true;
        s.up_next = ids.iter().skip(1).take(2).copied().collect();
        s.context_ids = ids.iter().skip(3).copied().collect();
        s.context_pos = 0;
        s.context_len = s.library.len() as u32;
    }
}

/// The full-page Now Playing route with a live track and queue (seeded by
/// `scene_queue`), so `--snap --scene now-playing` and the a11y sweep capture
/// the large-cover-plus-queue layout.
pub(crate) fn scene_now_playing(s: &mut State) {
    scene_queue(s);
    // A few greyed "previously played" rows (oldest-first, `(id, pos)`) so the shallow snapshot +
    // a11y sweep capture the history band (the deep scene buries it under the long context).
    let ids: Vec<u32> = s.library.iter().map(|t| t.id).collect();
    s.previously_played = ids
        .iter()
        .enumerate()
        .skip(9)
        .take(3)
        .map(|(i, &id)| (id, i as u32))
        .collect();
    s.sidebar_collapsed = false; // deterministic snapshot regardless of saved config
    s.route = Route::NowPlaying;
}
/// Now Playing with a DEEP queue (the whole loaded library upcoming), so `--snap`
/// shows the page's queue overflowing and scrolling, scrollbar at the right edge.
pub(crate) fn scene_now_playing_deep(s: &mut State) {
    let ids: Vec<u32> = s.library.iter().map(|t| t.id).collect();
    if let Some(&first) = ids.first() {
        s.now_playing_id = Some(first);
        s.playing = true;
        s.up_next = ids.iter().skip(1).take(3).copied().collect();
        s.context_ids = ids.iter().skip(4).copied().collect();
        s.context_pos = 0;
        s.context_len = s.library.len() as u32;
        // A few "previously played" rows (oldest-first, `(id, pos)`), so --snap and the a11y
        // sweep capture the greyed history band at the top of the page queue.
        s.previously_played = ids
            .iter()
            .enumerate()
            .skip(8)
            .take(5)
            .map(|(i, &id)| (id, i as u32))
            .collect();
    }
    s.sidebar_collapsed = false; // deterministic snapshot regardless of saved config
    s.route = Route::NowPlaying;
}
/// Now Playing with a track playing but NOTHING queued or upcoming, so `--snap`
/// shows the empty-queue state beside the cover.
pub(crate) fn scene_now_playing_empty(s: &mut State) {
    let first = s.library.first().map(|t| t.id);
    s.now_playing_id = first;
    s.playing = first.is_some();
    s.up_next = Vec::new();
    s.context_ids = Vec::new();
    s.sidebar_collapsed = false; // deterministic snapshot regardless of saved config
    s.route = Route::NowPlaying;
}
/// Now Playing with NOTHING playing at all (no current track), so `--snap` shows
/// the placeholder cover + "nothing playing" copy.
pub(crate) fn scene_now_playing_idle(s: &mut State) {
    s.now_playing_id = None;
    s.playing = false;
    s.up_next = Vec::new();
    s.context_ids = Vec::new();
    s.sidebar_collapsed = false; // deterministic snapshot regardless of saved config
    s.route = Route::NowPlaying;
}
/// Now Playing on the LIGHT ("day") theme, so `--snap` verifies the ambient cover
/// wash and foreground contrast hold up on a light background too.
pub(crate) fn scene_now_playing_light(s: &mut State) {
    scene_queue(s);
    s.active_theme = "day".to_string();
    s.sidebar_collapsed = false; // deterministic snapshot regardless of saved config
    s.route = Route::NowPlaying;
}
/// Now Playing with the richest-scan album's track playing and its scan thumbnails warmed
/// headless, so `--snap --scene now-playing-scans` captures the embedded Scans strip with
/// REAL decoded images (verifies the album-scans path on the Now Playing page).
pub(crate) fn scene_now_playing_scans(s: &mut State) {
    scene_queue(s);
    // `SOUL_PROBE_ALBUM` picks a specific album by name substring (to diagnose one album);
    // otherwise the richest-scan album (mirrors `scene_album_scans`).
    let needle = std::env::var("SOUL_PROBE_ALBUM")
        .ok()
        .map(|n| n.to_lowercase());
    let chosen: Option<AlbumUidRef> = if let Some(needle) = &needle {
        s.library
            .iter()
            .find(|t| {
                t.album
                    .as_deref()
                    .is_some_and(|a| a.to_lowercase().contains(needle))
            })
            .and_then(|t| t.album_ref)
    } else {
        let mut best: Option<(AlbumUidRef, usize)> = None;
        let mut seen = std::collections::HashSet::new();
        for a in s.library.iter().filter_map(|t| t.album_ref) {
            if !seen.insert((a.source_uid, a.album_uid)) {
                continue;
            }
            if let Some(m) = s.scan_model(&a) {
                let n = m.items.len();
                if best.is_none_or(|(_, bn)| n > bn) {
                    best = Some((a, n));
                }
            }
        }
        best.map(|(a, _)| a)
    };
    if let Some(a) = chosen {
        if let Some(id) = s
            .library
            .iter()
            .find(|t| t.album_ref == Some(a))
            .map(|t| t.id)
        {
            s.now_playing_id = Some(id);
            s.np_cover_shown = Some(id);
            s.playing = true;
        }
        s.media.wire(std::sync::Arc::new(|| {}));
        s.media.rebind_library(&s.host);
        s.content_pane_w_px.set(1600.0);
        if let Some(model) = s.scan_model(&a) {
            // Warm at the SAME size the NP strip's `cell` requests (`cell_w.max(cell_h)`,
            // cell_w ~122 at a 1600-wide pane), so the snapshot's cache read hits.
            let cell_w = 122.0_f32;
            for it in &model.items {
                let aspect = it
                    .dims
                    .map_or(1.0, |(w, h)| f32::from(h) / f32::from(w))
                    .clamp(0.3, 3.0);
                warm_scan_for_scene(
                    s,
                    a,
                    it,
                    media::DisplaySize {
                        px: cell_w.max(cell_w * aspect),
                        scale: 2.0,
                    },
                );
            }
        }
    }
    s.sidebar_collapsed = false;
    // Show the PAGE (not the mobile menu) when snapped at a phone-width `--size`, so the
    // Now Playing page's mobile reflow is what the snapshot captures. Ignored on desktop.
    s.mobile_show_content = true;
    s.route = Route::NowPlaying;
}

/// Now-playing with a signal path (DSD64 decoded to 44.1 kHz, resampled to a
/// 48 kHz device, ReplayGain on) so `--snap` can capture the collapsed
/// signal-path line under the artist.
pub(crate) fn scene_signal_path(s: &mut State) {
    scene_queue(s);
    s.replaygain_mode = ReplayGainMode::Track;
    s.signal_path = Some(SignalPath {
        source: SourceFormat::Dsd { rate_hz: 2_822_400 },
        codec: SourceCodec::Dsd,
        decoded_rate: 44_100,
        decoded_bits: 24,
        channels: 2,
        replay_gain_db: 2.3,
        device_rate: 48_000,
        resampling: true,
        output_bits: 24,
        exclusive: false,
        loudness: Some(TrackLoudness {
            integrated_lufs: -14.2,
            lra: 9.5,
            true_peak_dbtp: -0.8,
            plr: 13.4,
            dr: 12.0,
        }),
    });
}

/// Same, with the expanded stage-by-stage signal-path panel open.
pub(crate) fn scene_signal_path_open(s: &mut State) {
    scene_signal_path(s);
    s.signal_path_open = true;
}

/// The managed-library organize modal mid-flow, on the Music Data tab, with a
/// small real `Confirm` plan so `--snap` captures the scrim + card + the
/// audio/side-file and copy/skip counts, the folder-inferred disc warning, the
/// side-files-left list and the Confirm/Cancel buttons. Pair with `--size 1100x860`.
pub(crate) fn scene_organize_confirm(s: &mut State) {
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::MusicData;
    let dest = PathBuf::from("/Users/you/Music/Managed");
    // `LeftInPlace` is core-constructed only, so the left list is set on the
    // summary directly.
    let mut phase = OrganizePhase::confirm(
        organize::OrganizePlan {
            dest_root: dest.clone(),
            entries: vec![
                organize::PlanEntry::new(
                    PathBuf::from("Daft Punk - One More Time.flac"),
                    dest.join("Daft Punk/Discovery/01 - One More Time.flac"),
                    organize::Action::Copy,
                    organize::EntryKind::Audio,
                ),
                organize::PlanEntry::new(
                    PathBuf::from("Daft Punk - Aerodynamic.flac"),
                    dest.join("Daft Punk/Discovery/02 - Aerodynamic.flac"),
                    organize::Action::Copy,
                    organize::EntryKind::Audio,
                ),
                organize::PlanEntry::new(
                    PathBuf::from("already-there.flac"),
                    dest.join("Daft Punk/Discovery/01 - One More Time.flac"),
                    organize::Action::SkipDuplicate,
                    organize::EntryKind::Audio,
                ),
                organize::PlanEntry::new(
                    PathBuf::from("Discovery/Discovery.log"),
                    dest.join("Daft Punk/Discovery/Discovery.log"),
                    organize::Action::Copy,
                    organize::EntryKind::SideFile,
                ),
            ],
            folder_inferred_discs: vec![PathBuf::from("Alive 2007")],
            ..Default::default()
        },
        "artist-album",
    );
    if let OrganizePhase::Confirm { summary, .. } = &mut phase {
        summary.left = vec![organize_job::LeftAlbum {
            folder: "Downloads".to_string(),
            reason: organize::SideFilesLeft::AtSourceRoot,
            files: 2,
            names: vec!["cover.jpg".to_string(), "notes.txt".to_string()],
        }];
    }
    s.organize = Some(phase);
}

/// Two user playlists (one populated, one empty) built entirely in memory, so
/// the Playlists list + detail pages and the add-to-playlist overlay render
/// their rows and controls without touching the user's on-disk store. Returns
/// the populated playlist's id. Entries use synthetic local locators (the
/// snapshot/scene host has no scanned library; rows render regardless).
pub(crate) fn a11y_seed_playlists(s: &mut State) -> playlists::PlaylistId {
    let entry = |title: &str, path: &str| playlists::PlaylistEntry {
        locator: soul_player_host::TrackLocator::Local {
            path: path.to_string(),
        },
        snapshot: soul_player_host::TrackSnapshot {
            title: title.to_string(),
            artist: "Test Artist".to_string(),
            album: "Test Album".to_string(),
            duration_secs: 212,
            track_no: None,
            disc_no: None,
        },
        mbid: None,
        track_ref: None,
        audio_key: None,
    };
    s.playlists = playlists::PlaylistStore::in_memory(vec![
        (
            "Evening Mix",
            vec![
                entry("Aria", "/music/aria.flac"),
                entry("Bolero", "/music/bolero.flac"),
            ],
        ),
        ("Empty Set", Vec::new()),
    ]);
    s.playlists.list()[0].id
}

/// The Playlists list page, with one populated and one empty playlist.
pub(crate) fn scene_playlists(s: &mut State) {
    a11y_seed_playlists(s);
    s.route = Route::Playlists;
}
/// The New-playlist dialog open over the Playlists page, for `--snap` + the a11y
/// sweep of its field and buttons.
pub(crate) fn scene_new_playlist(s: &mut State) {
    a11y_seed_playlists(s);
    s.route = Route::Playlists;
    s.playlists_adding = true;
}

/// A playlist's detail page: hero, track rows, reorder grips, and the
/// cover/rename/delete controls.
pub(crate) fn scene_playlist_detail(s: &mut State) {
    let pid = a11y_seed_playlists(s);
    s.route = Route::Playlist;
    s.open_playlist = Some(pid);
}

/// The "Edit details" dialog (name + description + cover) open over a playlist's
/// detail page, for `--snap` + the a11y sweep of its field/cover/buttons.
pub(crate) fn scene_playlist_edit(s: &mut State) {
    let pid = a11y_seed_playlists(s);
    s.route = Route::Playlist;
    s.open_playlist = Some(pid);
    s.playlist_rename_buf =
        rune::TextEdit::new(s.playlists.get(pid).map_or_default(|p| p.name.clone()));
    s.playlist_desc_buf = rune::TextEdit::new("A few late-night favourites".to_string());
    s.playlist_renaming = Some(pid);
}

/// The add-to-playlist overlay (pick rows + the new-playlist field) over the
/// now-playing track.
pub(crate) fn scene_add_to_playlist_open(s: &mut State) {
    a11y_seed_playlists(s);
    open_add_to_playlist(s, 1);
}

/// The "Edit Artwork" CROP dialogue over an album detail page: pan/zoom a real
/// gradient image behind the fixed SQUARE frame (an album → square; an artist
/// would be a circle), so `--snap` captures the frame + image + zoom buttons +
/// footer and the a11y sweep covers its buttons. Writes a real, decodable
/// landscape PNG to a temp file (the cropper decodes + renders it; wider than
/// tall so the square frame leaves horizontal pan room).
pub(crate) fn scene_artwork_crop(s: &mut State) {
    use views::detail_page::{ArtworkCrop, ArtworkTarget};
    let open = s
        .library
        .iter()
        .find_map(|t| {
            t.album
                .as_deref()
                .filter(|a| !a.is_empty())
                .map(|n| AlbumRef {
                    key: t.album_key,
                    name: n.to_string(),
                    album: t.album_ref,
                })
        })
        .unwrap_or_else(|| AlbumRef {
            key: 0,
            name: "Album".to_string(),
            album: None,
        });
    let album = views::albums::resolve_album(&s.grouped_albums(), &open).map_or_else(
        || covers::AlbumIdentity::new(soul_player_host::unlocated_album_identity_key(&open.name)),
        |a| a.identity.clone(),
    );
    s.route = Route::Album;
    s.open_album = Some(open);
    let (w, h) = (480u32, 320u32);
    let mut img = image::RgbImage::new(w, h);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = image::Rgb([(x * 255 / w) as u8, (y * 255 / h) as u8, 160]);
    }
    let path = std::env::temp_dir().join(format!(
        "soul_rune_scene_artwork_crop_{}.png",
        std::process::id()
    ));
    let _ = img.save(&path);
    let scale = views::artwork_crop::FRAME / (w.min(h) as f32);
    s.artwork_crop = Some(ArtworkCrop {
        target: ArtworkTarget::Album(album),
        source: path,
        src_w: w,
        src_h: h,
        scale,
        offset: (0.0, 0.0),
    });
}

/// The "Edit Artwork" MANAGE dialogue (the pencil's select step: Change/Cancel,
/// no cover set so no Delete) for the a11y sweep + snapshots.
pub(crate) fn scene_artwork_edit(s: &mut State) {
    use views::detail_page::ArtworkTarget;
    let open = s
        .library
        .iter()
        .find_map(|t| {
            t.album
                .as_deref()
                .filter(|a| !a.is_empty())
                .map(|n| AlbumRef {
                    key: t.album_key,
                    name: n.to_string(),
                    album: t.album_ref,
                })
        })
        .unwrap_or_else(|| AlbumRef {
            key: 0,
            name: "Album".to_string(),
            album: None,
        });
    let album = views::albums::resolve_album(&s.grouped_albums(), &open).map_or_else(
        || covers::AlbumIdentity::new(soul_player_host::unlocated_album_identity_key(&open.name)),
        |a| a.identity.clone(),
    );
    s.route = Route::Album;
    s.open_album = Some(open);
    s.artwork_edit = Some(ArtworkTarget::Album(album));
}

/// The title-bar remote-health popover, over a seeded online remote server, so
/// the indicator renders and the popover opens.
pub(crate) fn scene_remote_health_open(s: &mut State) {
    s.sources.push(soul_player_host::SourceStatus {
        path: PathBuf::from("http://library.test"),
        enabled: true,
        available: true,
        track_count: 128,
        kind: soul_player_host::SourceKind::Remote {
            url: "http://library.test".to_string(),
        },
        remote: Some(soul_player_host::RemoteHealth {
            online: true,
            latency_ms: Some(24),
            server_version: Some("0.3.0".to_string()),
            index_version: Some(7),
            last_checked_unix: Some(1_700_000_000),
        }),
        index_skew: None,
    });
    s.remote_health_open = true;
}
