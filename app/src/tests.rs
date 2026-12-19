use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use rune::{Cursor, Env, FileDialogKind, Mods, Runtime, WheelEvent};
use soul_player_host::{RemoteHealth, SourceKind};

use super::*;
// The profile model types are only used by the profile tests (production code
// reaches them through `soul_player_host::` full paths).
use crate::views::sidebar::{DEFAULT_WIDTH, MAX_WIDTH, MIN_WIDTH, STRIP_WIDTH};
use soul_player_host::{DspChain, Profile, ProfileSet};

/// `n` synthetic tracks with a realistic fan-out (~12 tracks/album, ~8 albums/
/// artist, 10 genres), the library shape the scale profiling and guard tests build on.
fn synth_tracks(n: u32) -> Vec<TrackView> {
    (0..n)
        .map(|i| {
            let album = i / 12;
            let artist = album / 8;
            TrackView {
                id: i,
                title: Some(format!("Track {i}")),
                artist: Some(std::sync::Arc::from(format!("Artist {artist}"))),
                album: Some(std::sync::Arc::from(format!("Album {album}"))),
                genre: Some(std::sync::Arc::from(format!("Genre {}", artist % 10))),
                duration_secs: 180.0,
                remote_source: None,
                original_date: 0,
                release_date: 0,
                loudness: None,
                format: None,
                album_key: album,
                ..Default::default()
            }
        })
        .collect()
}

/// Regression guard (CI-run, NOT `#[ignore]`'d) for the `virtual_rows_version` fix:
/// a COMMITTING frame on the tracks list, the view re-running, which a playback tick
/// triggers ~8x/sec, must allocate O(window), NOT O(library). Without the version the
/// list re-keys every row (a `format!` per row), so the alloc count scales with the
/// library size; with it, a committing frame is the mounted window plus the shell,
/// independent of length. So a 10x-larger library must not cost ~10x the allocations.
#[test]
fn a_committing_frame_allocates_independently_of_library_size() {
    let commit_allocs = |n: u32| -> u64 {
        let mut s = State::new(PlayerHandle::offline());
        s.library = synth_tracks(n);
        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, view, (1280.0, 900.0), env);
        rt.update(|s: &mut State, _tx: &mut Tx| s.route = Route::Library);
        rt.frame(0.0); // establish the virtual list
        rt.frame(1.0); // settle the mounted window
        rt.invalidate(); // force the next frame to re-run the view (as a tick does)
        alloc_probe::measure(|| rt.frame(2.0)).1.allocs
    };
    let small = commit_allocs(2_000);
    let large = commit_allocs(20_000);
    // With the version both are O(window), so the 10x library is NOT ~10x the
    // allocations; without it, `large` carries ~18k extra per-row key allocations.
    // A generous bound that still fails loudly on a regression:
    assert!(
        large <= small + 4_000,
        "a committing frame scaled with the library ({small} allocs at 2k tracks vs \
             {large} at 20k): the tracks list is re-keying every row, is \
             virtual_rows_version missing?"
    );
}

/// Repro for "resizing the window DOWN keeps the old (wider) grid width, which
/// shoves the `_ [] X` controls off the top-right". The browse chain
/// (shell → content → albums → scroll) has `min_h(0)` but no `min_w(0)`, so the
/// grid's min-content latches every ancestor wide: on resize-down the whole app
/// overflows the narrower window instead of the grid reflowing. The grid must fit
/// the new width AND the titlebar band (which carries the controls at its right
/// edge) must stay inside the window.
#[test]
fn shrinking_the_window_reflows_the_album_grid_and_keeps_the_controls_in_view() {
    let env = Env {
        system_dark: true,
        scale: 1.0,
    };
    let _locale = config::use_test_locale("en"); // deterministic + no locale race
    let mut s = State::new(PlayerHandle::offline());
    seed_demo_library(&mut s);
    s.route = Route::Albums;
    let mut rt = Runtime::new(s, view, (2000.0, 1000.0), env);
    rt.frame(0.0);
    rt.frame(0.0); // settle wide, the grid fills 2000pt
    let narrow = 1000.0_f32;
    rt.set_viewport((narrow, 1000.0), 1.0); // drag the window smaller
    rt.frame(0.0);
    rt.frame(0.0); // let the grid catch up to the narrower width

    let mut max_card_right = 0.0f32;
    for slot in 0..20 {
        if let Some((r, op)) = rt.presented(&format!("album-{slot}"))
            && op > 0.01
        {
            max_card_right = max_card_right.max(r[0] + r[2]);
        }
    }
    assert!(max_card_right > 0.0, "album cards render after the resize");
    assert!(
        max_card_right <= narrow + 1.0,
        "after shrinking to {narrow}pt the album grid stayed wide and overflows (a card \
             reaches {max_card_right}pt), it must reflow to the narrower window"
    );

    let (band, _) = rt.presented("titlebar").expect("the titlebar band renders");
    assert!(
        band[0] + band[2] <= narrow + 1.0,
        "the titlebar band overflows the {narrow}pt window (right={}), overflow is what \
             pushes the _ [] X controls off the top-right",
        band[0] + band[2]
    );
}

/// A non-full LAST row of the album grid must left-align its cards under the columns of the
/// full rows above. Regression for the `grid::FILL_SLOP` cap leaking into a partial row: with
/// fewer cards than `cols` sharing the full-width row, each grew to its `card_w + FILL_SLOP`
/// max (the full rows sit at exactly `card_w`), so every column past the first crept right of
/// the rows above by a growing multiple of `FILL_SLOP`. Rects are `[x, y, w, h]`.
#[test]
fn the_album_grids_partial_last_row_aligns_with_the_columns_above() {
    let env = Env {
        system_dark: true,
        scale: 1.0,
    };
    let _locale = config::use_test_locale("en");
    let mut s = State::new(PlayerHandle::offline());
    seed_demo_library(&mut s); // 20 albums
    s.route = Route::Albums;
    // A wide window so the grid runs several columns and 20 albums leave a partial last row.
    let mut rt = Runtime::new(s, view, (1400.0, 900.0), env);
    rt.frame(0.0);
    rt.frame(0.0);

    // Every visible album card's rect.
    let mut cards: Vec<[f32; 4]> = Vec::new();
    for slot in 0..20 {
        if let Some((r, op)) = rt.presented(&format!("album-{slot}"))
            && op > 0.01
        {
            cards.push(r);
        }
    }
    assert!(cards.len() >= 12, "the demo album grid renders its cards");
    // Bucket cards into rows by their top y (rows are ~a card height apart; same-row cards
    // share a top edge), then order each row left to right.
    let row_key = |y: f32| (y / 8.0).round() as i32;
    cards.sort_by(|a, b| {
        row_key(a[1])
            .cmp(&row_key(b[1]))
            .then(a[0].partial_cmp(&b[0]).unwrap())
    });
    let first_key = row_key(cards[0][1]);
    let first_row: Vec<[f32; 4]> = cards
        .iter()
        .copied()
        .filter(|c| row_key(c[1]) == first_key)
        .collect();
    let cols = first_row.len();
    assert!(
        cols >= 6,
        "expected a multi-column grid, got {cols} columns"
    );
    let last_key = row_key(cards.last().unwrap()[1]);
    let last_row: Vec<[f32; 4]> = cards
        .iter()
        .copied()
        .filter(|c| row_key(c[1]) == last_key)
        .collect();
    assert!(
        last_row.len() < cols,
        "test needs a PARTIAL last row: {cols} columns but the last row has {} cards",
        last_row.len()
    );

    // Each last-row card's left edge must sit under the same column of the full first row.
    for (col, card) in last_row.iter().enumerate() {
        let want_x = first_row[col][0];
        let got_x = card[0];
        assert!(
            (got_x - want_x).abs() < 0.5,
            "the last row's column {col} card is at x={got_x:.2} but the column above it is at \
             x={want_x:.2} (drift {:.2}pt): a partial last row must align with the grid",
            got_x - want_x
        );
    }
}

/// The Now Playing page's big cover scales with the content pane on a wide window
/// (clamped to `[300, 720]`pt) and folds to the fixed mobile width on a narrow one. The
/// page's own pane width (not the window's) decides the fold. Rects are `[x, y, w, h]`.
#[test]
fn now_playing_page_cover_scales_wide_and_narrow() {
    let env = Env {
        system_dark: true,
        scale: 1.0,
    };
    let _locale = config::use_test_locale("en"); // deterministic + no locale race
    let rect_of = |window_w: f32, key: &str| -> ([f32; 4], f32) {
        let mut s = State::new(PlayerHandle::offline());
        s.sidebar_width = 240.0; // deterministic pane width (window - 240)
        s.sidebar_collapsed = false;
        s.mobile_show_content = true; // show the PAGE (not the menu) at phone-width windows
        seed_demo_library(&mut s);
        scene_now_playing(&mut s); // route = NowPlaying with a current track
        let mut rt = Runtime::new(s, view, (window_w, 900.0), env);
        rt.frame(0.0); // first frame measures the page pane width
        rt.frame(0.0); // second frame picks desktop/mobile from that width
        rt.presented(key).unwrap_or(([0.0; 4], 0.0))
    };
    let hero_rect = |window_w: f32| -> [f32; 4] {
        let (hero, hop) = rect_of(window_w, "np-hero");
        assert!(hop > 0.01, "the cover hero is visible at {window_w}pt");
        hero
    };
    // Wide window (1600pt -> ~1360pt pane): the cover scales with the pane, clamped.
    let hero = hero_rect(1600.0);
    assert!(
        (300.0..=721.0).contains(&hero[2]),
        "wide: the cover hero scales with the pane, clamped to [300, 720]pt, got {}",
        hero[2]
    );
    // Narrow window (760pt -> ~520pt pane, below the 640 page-fold): fixed mobile width.
    let hero = hero_rect(760.0);
    assert!(
        (hero[2] - 360.0).abs() < 2.0,
        "narrow: the cover hero folds to its mobile width (360pt), got {}",
        hero[2]
    );
    // Phone-width window (360pt, mobile shell showing the page full-width): the cover must FIT
    // the content area (pane - 2*20pt mobile padding = ~320pt), not overflow at the fixed 360.
    let hero = hero_rect(360.0);
    assert!(
        hero[2] > 0.0 && hero[2] <= 321.0,
        "phone-width: the cover fits the content area (<=320pt), got {}",
        hero[2]
    );
    // ...and the WHOLE content block (cover + stacked context + lyrics) fits the pane too, so
    // no card/heading min-content latches the page wider than a phone screen (horizontal overflow).
    let (block, bop) = rect_of(360.0, "np-block");
    assert!(bop > 0.01, "the content block renders at phone width");
    assert!(
        block[0] + block[2] <= 361.0,
        "phone-width: the content block stays within the 360pt pane (right edge {}pt)",
        block[0] + block[2]
    );
}

/// Clicking an album card's artist (the "Artist · year" subtitle on the Albums page)
/// navigates to that artist's page, not the album.
#[test]
fn clicking_an_album_card_artist_opens_that_artist() {
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    let mut t = album_track(1, "Some Song");
    t.artist = Some("Zephyr Quartet".into());
    t.album_artist = Some("Zephyr Quartet".into());
    t.artists = Vec::new();
    s.library = vec![t];
    s.route = Route::Albums;
    let env = Env {
        system_dark: true,
        scale: 1.0,
    };
    let mut rt = Runtime::new(s, view, (1400.0, 900.0), env);
    rt.frame(0.0);
    rt.frame(0.0); // let the album grouping build + the grid mount
    assert!(
        rt.state.route == Route::Albums,
        "still on the Albums page before the click"
    );
    let (x, y) = rt
        .find("Zephyr Quartet")
        .expect("the album card's artist subtitle is a findable link");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert!(
        rt.state.route == Route::Artist,
        "clicking the card's artist name navigates to the artist page, not the album"
    );
    assert_eq!(rt.state.open_artist.as_deref(), Some("Zephyr Quartet"));
}

/// e2e: a track whose artist is a combined "A; B" with no credit list (what an
/// overlay override that SPLIT a weirdly-combined artist produces) renders a
/// SEPARATE card per artist in the Artists grid - the split is visible in the UI,
/// not one combined "A; B" card.
#[test]
fn a_split_artist_renders_a_card_per_artist_in_the_grid() {
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    let mut t = album_track(1, "Song");
    t.artist = Some("Artist A; Artist B".into());
    t.artists = Vec::new(); // no credit list -> the single-field split path
    s.library = vec![t];
    // Pin the credit view (the default is read from the user's config, which a test
    // must not depend on): AllCredits groups by the track artist, where the split
    // lives.
    s.artist_credit_view = config::ArtistCreditView::AllCredits;
    s.route = Route::Artists;
    let env = Env {
        system_dark: true,
        scale: 1.0,
    };
    let mut rt = Runtime::new(s, view, (1400.0, 900.0), env);
    for _ in 0..4 {
        rt.frame(0.0);
    }
    assert!(
        rt.presented("artist-0").is_some(),
        "the first split artist has a card"
    );
    assert!(
        rt.presented("artist-1").is_some(),
        "the SECOND split artist has its own card too (not one combined bucket)"
    );
    // The grouping that drives the grid holds both names, split out of "A; B".
    let names: Vec<String> = rt
        .state
        .grouped_artists()
        .iter()
        .map(|a| a.name.clone())
        .collect();
    assert_eq!(names.len(), 2, "exactly two artists: {names:?}");
    assert!(
        names.contains(&"Artist A".to_string()) && names.contains(&"Artist B".to_string()),
        "both split artists are present: {names:?}"
    );
}

/// e2e: navigating from a split-out artist's card opens THAT artist's detail page
/// (open_artist is the single name, not the combined "A; B" string) - the split
/// artist is a real, navigable page.
#[test]
fn navigating_to_a_split_artist_opens_its_own_page() {
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    let mut t = album_track(1, "Song");
    t.artist = Some("Artist A; Artist B".into());
    t.artists = Vec::new();
    s.library = vec![t];
    // Pin the credit view (the default is read from the user's config, which a test
    // must not depend on): AllCredits groups by the track artist, where the split
    // lives.
    s.artist_credit_view = config::ArtistCreditView::AllCredits;
    s.route = Route::Artists;
    let env = Env {
        system_dark: true,
        scale: 1.0,
    };
    let mut rt = Runtime::new(s, view, (1400.0, 900.0), env);
    for _ in 0..4 {
        rt.frame(0.0);
    }
    // Find the split-out "Artist B" card by its grouping slot (robust to grid
    // ordering) and click its caption (the title row navigates; the cover carries
    // the hover-play affordance).
    let idx = rt
        .state
        .grouped_artists()
        .iter()
        .position(|a| a.name == "Artist B")
        .expect("Artist B is one of the split artists");
    let (r, _) = rt
        .presented(&format!("artist-{idx}"))
        .expect("the Artist B card renders");
    let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] - 8.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert!(
        rt.state.route == Route::Artist,
        "clicking opens an artist page"
    );
    assert_eq!(
        rt.state.open_artist.as_deref(),
        Some("Artist B"),
        "it opens the split-out artist, NOT the combined \"Artist A; Artist B\" string"
    );
    rt.frame(0.0);
    assert!(
        rt.presented("artist-detail").is_some(),
        "the artist detail page renders for the split-out artist"
    );
}

/// e2e: a track whose genre is a combined "Rock; Pop" with no multi-genre list (what a
/// Fix-Tags genre edit produces) renders a SEPARATE tile per genre in the Genres grid -
/// the same split the Artists view does, now verified through the Genres UI.
#[test]
fn a_split_genre_renders_a_tile_per_genre_in_the_grid() {
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    let t = genre_track(1, "Rock; Pop"); // single `genre` field, empty `genres` list
    s.library = vec![t];
    s.route = Route::Genres;
    let env = Env {
        system_dark: true,
        scale: 1.0,
    };
    let mut rt = Runtime::new(s, view, (1400.0, 900.0), env);
    for _ in 0..4 {
        rt.frame(0.0);
    }
    assert!(
        rt.presented("genre-tile-0").is_some(),
        "the first split genre has a tile"
    );
    assert!(
        rt.presented("genre-tile-1").is_some(),
        "the SECOND split genre has its own tile too (not one combined bucket)"
    );
    let names: Vec<String> = rt
        .state
        .grouped_genres()
        .iter()
        .map(|g| g.name.clone())
        .collect();
    assert_eq!(names.len(), 2, "exactly two genres: {names:?}");
    assert!(
        names.contains(&"Rock".to_string()) && names.contains(&"Pop".to_string()),
        "both split genres are present: {names:?}"
    );
}

/// e2e: navigating from a split-out genre's tile opens THAT genre's detail page
/// (open_genre is the single name, not the combined "Rock; Pop" string).
#[test]
fn navigating_to_a_split_genre_opens_its_own_page() {
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    let t = genre_track(1, "Rock; Pop");
    s.library = vec![t];
    s.route = Route::Genres;
    let env = Env {
        system_dark: true,
        scale: 1.0,
    };
    let mut rt = Runtime::new(s, view, (1400.0, 900.0), env);
    for _ in 0..4 {
        rt.frame(0.0);
    }
    let idx = rt
        .state
        .grouped_genres()
        .iter()
        .position(|g| g.name == "Pop")
        .expect("Pop is one of the split genres");
    let (r, _) = rt
        .presented(&format!("genre-tile-{idx}"))
        .expect("the Pop genre tile renders");
    let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert!(
        rt.state.route == Route::Genre,
        "clicking opens a genre page"
    );
    assert_eq!(
        rt.state.open_genre.as_deref(),
        Some("Pop"),
        "it opens the split-out genre, NOT the combined \"Rock; Pop\" string"
    );
}

/// metadata_remote_only drives the embed-destination gating: true only when EVERY
/// track is remote (no local file to embed into), false for empty / local / mixed.
#[test]
fn metadata_remote_only_detects_a_remote_only_library() {
    let mut s = State::new(PlayerHandle::offline());
    assert!(
        !metadata_remote_only(&s),
        "an empty library is not remote-only"
    );

    let local = album_track(1, "Local");
    let mut remote = album_track(2, "Remote");
    remote.remote_source = Some("https://srv".into());

    s.library = vec![local, remote.clone()];
    assert!(
        !metadata_remote_only(&s),
        "a mixed library has a local file to embed"
    );

    s.library = vec![remote];
    assert!(
        metadata_remote_only(&s),
        "an all-remote library is remote-only"
    );
}

/// e2e: the split fallback also holds for the Main (album-artists) credit view - a
/// combined album_artist "Band X; Band Y" with no album-artist credit list renders a
/// SEPARATE card per album-artist, same as the track-artist split.
#[test]
fn a_split_album_artist_renders_per_artist_in_main_view() {
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    let mut t = album_track(1, "Song");
    t.album_artist = Some("Band X; Band Y".into());
    // The album-artist credit list (album_artists) is empty by default, so Main falls
    // back to the single album_artist field and splits it.
    s.library = vec![t];
    s.artist_credit_view = config::ArtistCreditView::Main;
    s.route = Route::Artists;
    let env = Env {
        system_dark: true,
        scale: 1.0,
    };
    let mut rt = Runtime::new(s, view, (1400.0, 900.0), env);
    for _ in 0..4 {
        rt.frame(0.0);
    }
    assert!(
        rt.presented("artist-0").is_some(),
        "the first split album-artist has a card"
    );
    assert!(
        rt.presented("artist-1").is_some(),
        "the SECOND split album-artist has its own card too"
    );
    let names: Vec<String> = rt
        .state
        .grouped_artists()
        .iter()
        .map(|a| a.name.clone())
        .collect();
    assert_eq!(names.len(), 2, "exactly two album-artists: {names:?}");
    assert!(
        names.contains(&"Band X".to_string()) && names.contains(&"Band Y".to_string()),
        "both split album-artists are present: {names:?}"
    );
}

/// Clicking the playing track's artist (on the Now Playing page / player bar / queue
/// row, which share the artist-link helper) navigates to that artist's page.
#[test]
fn clicking_the_now_playing_artist_opens_that_artist() {
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    let mut t = album_track(1, "Solo");
    t.artist = Some("Zephyr Quartet".into());
    t.artists = Vec::new();
    s.library = vec![t];
    s.now_playing_id = Some(1);
    s.playing = true;
    s.route = Route::NowPlaying;
    let env = Env {
        system_dark: true,
        scale: 1.0,
    };
    let mut rt = Runtime::new(s, view, (1400.0, 900.0), env);
    rt.frame(0.0);
    rt.frame(0.0);
    assert!(
        rt.state.route == Route::NowPlaying,
        "still on Now Playing before the click"
    );
    let (x, y) = rt
        .find("Zephyr Quartet")
        .expect("the playing track's artist is a findable link");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert!(
        rt.state.route == Route::Artist,
        "clicking the now-playing artist navigates to the artist page"
    );
    assert_eq!(rt.state.open_artist.as_deref(), Some("Zephyr Quartet"));
}

/// Clicking the now-playing PAGE's album name navigates to that album's page (the album
/// line is a `link_to_album`, like the artist line above it).
#[test]
fn clicking_the_now_playing_album_opens_that_album() {
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    let mut t = album_track(1, "Solo");
    t.album = Some("Album Two".into());
    s.library = vec![t];
    s.now_playing_id = Some(1);
    s.playing = true;
    s.route = Route::NowPlaying;
    let env = Env {
        system_dark: true,
        scale: 1.0,
    };
    let mut rt = Runtime::new(s, view, (1400.0, 900.0), env);
    rt.frame(0.0);
    rt.frame(0.0);
    assert!(
        rt.state.route == Route::NowPlaying,
        "still on Now Playing before the click"
    );
    let (x, y) = rt
        .find("Album Two")
        .expect("the playing track's album is a findable link");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert!(
        rt.state.route == Route::Album,
        "clicking the now-playing album navigates to the album page"
    );
    assert_eq!(
        rt.state.open_album.as_ref().map(|r| r.name.as_str()),
        Some("Album Two")
    );
}

/// The album-detail hero subtitle ("Artist . year") links its artist, matching the album
/// card. The album artist differs from the per-track artist so the hero's name is the one
/// found (not a track row's artist link).
#[test]
fn album_detail_hero_subtitle_artist_is_a_link() {
    let mut s = State::new(PlayerHandle::offline());
    let mut t = album_track(1, "Opening");
    t.album = Some("Album Two".into());
    t.album_artist = Some("Artist Two".into()); // the album artist in the hero subtitle
    t.artist = Some("Artist One".into()); // a different per-track artist (the rows)
    t.artists = Vec::new();
    s.library = vec![t];
    s.route = Route::Album;
    s.open_album = Some(AlbumRef::by_name("Album Two"));
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1200.0, 800.0), env);
    rt.frame(0.0);
    let (x, y) = rt
        .find("Artist Two")
        .expect("the hero subtitle artist is a findable link");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert!(
        rt.state.route == Route::Artist,
        "clicking the hero subtitle artist opens the artist page"
    );
    assert_eq!(rt.state.open_artist.as_deref(), Some("Artist Two"));
}

/// A track tagged with a single comma-joined ARTIST ("A, B") is ONE artist entity: core
/// never splits on a comma (it would break real names that legitimately contain one), so
/// `t.artists` is empty and the row shows one link. Clicking it must still navigate to a
/// POPULATED artist page for "A, B" (its hero + Play All render), never the blank fallback,
/// so even this ambiguous tag never dead-ends.
#[test]
fn comma_joined_artist_navigates_to_a_populated_page() {
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    let mut solo = album_track(1, "Track One");
    solo.artist = Some("Artist One".into());
    solo.artists = Vec::new();
    let mut collab = album_track(2, "Track Two");
    collab.artist = Some("Artist Two, Artist Three".into()); // a single comma-joined field, no multi-value tag
    collab.artists = Vec::new();
    s.library = vec![solo, collab];
    s.route = Route::Library;
    let env = Env {
        system_dark: true,
        scale: 1.0,
    };
    let mut rt = Runtime::new(s, view, (1400.0, 900.0), env);
    rt.frame(0.0);
    rt.frame(0.0);
    let (x, y) = rt
        .find("Artist Two, Artist Three")
        .expect("the comma-joined artist is a findable link on the row");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    // The artist grouping warms off-thread on a cold visit; settle so the detail page
    // resolves rather than painting its skeleton.
    rt.settle_all();
    rt.frame(0.0);
    rt.frame(0.0);
    assert!(
        rt.state.route == Route::Artist,
        "clicking the comma-joined artist opens an artist page"
    );
    assert_eq!(
        rt.state.open_artist.as_deref(),
        Some("Artist Two, Artist Three")
    );
    assert!(
        rt.find("artist-play-all").is_some(),
        "the artist page is populated (hero + Play All), not a blank fallback"
    );
}

/// The Now Playing crossfade is driven MANUALLY from the poll clock (rune's own transitions/springs
/// are snapped by the `tx.instant()` each backend event commits with). `tick_np_crossfade` fades
/// between DIFFERENT cover sources but SWAPS WITHOUT A FADE between tracks that share a cover (same
/// album), the "don't crossfade when the cover doesn't change" case.
#[test]
fn np_crossfade_fades_across_albums_but_not_within_one() {
    use crate::state_ops::tick_np_crossfade;
    use crate::views::player::generated_seed_for_track;
    let mut s = State::new(PlayerHandle::offline());
    seed_demo_library(&mut s);
    let ids: Vec<u32> = s.library.iter().map(|t| t.id).collect();
    let a = ids[0];
    let seed_a = generated_seed_for_track(&s, a);
    let other_album = ids
        .iter()
        .copied()
        .find(|&i| generated_seed_for_track(&s, i) != seed_a)
        .expect("a track in a different album (different cover)");

    // Settle on `a` (a big step completes the fade-in at once).
    s.now_playing_id = Some(a);
    assert!(
        !tick_np_crossfade(&mut s, 1.0),
        "first fade completes in one big step"
    );
    assert_eq!(s.np_cover_shown, Some(a));
    assert_eq!(s.np_cover_fade, 1.0);

    // DIFFERENT album -> crossfade: the old becomes `prev`, the fade restarts and is partway.
    // The incoming cover is decoded (`np_cover_ready`), so the crossfade runs rather than holding
    // the old on top (the hold is exercised separately below).
    s.now_playing_id = Some(other_album);
    s.np_cover_ready.set(true);
    let still = tick_np_crossfade(&mut s, 0.05);
    assert_eq!(
        s.np_cover_prev,
        Some(a),
        "the outgoing cover is kept to fade out"
    );
    assert_eq!(s.np_cover_shown, Some(other_album));
    assert!(
        s.np_cover_fade > 0.0 && s.np_cover_fade < 1.0,
        "mid-fade progress: {}",
        s.np_cover_fade
    );
    assert!(still, "still animating mid-fade (keeps the poll waking)");
    tick_np_crossfade(&mut s, 1.0); // finish

    // SAME album as the current -> NO crossfade: swap instantly, fade stays settled, no `prev`.
    let cur = s.np_cover_shown.unwrap();
    let same_as_cur = ids
        .iter()
        .copied()
        .find(|&i| i != cur && generated_seed_for_track(&s, i) == generated_seed_for_track(&s, cur))
        .expect("another track in the current album");
    s.now_playing_id = Some(same_as_cur);
    assert!(
        !tick_np_crossfade(&mut s, 0.05),
        "same-album change does not animate"
    );
    // The shown cover is HELD at the album's current cover (NOT advanced to `same_as_cur`), so the
    // hero image stays a decoded cache hit and never blinks through a re-decode; only the title/
    // artist change, and those follow `now_playing_id` in `cover_hero`.
    assert_eq!(
        s.np_cover_shown,
        Some(cur),
        "the cover is held within the album (no re-decode blink)"
    );
    assert_ne!(
        s.np_cover_shown,
        Some(same_as_cur),
        "the cover is NOT re-resolved for the same-album track"
    );
    assert_eq!(s.np_cover_prev, None, "no outgoing cover to fade");
    assert_eq!(s.np_cover_fade, 1.0, "no crossfade within an album");
}

/// The cross-album crossfade HOLDS the outgoing cover fully opaque until the incoming one has a
/// decoded tier (`np_cover_ready`), so the old never fades out into a not-yet-decoded (dark) new
/// cover. The hold is bounded so an undecodable cover still releases.
#[test]
fn np_crossfade_holds_the_old_cover_until_the_new_one_has_a_tier() {
    use crate::state_ops::tick_np_crossfade;
    use crate::views::player::generated_seed_for_track;
    let mut s = State::new(PlayerHandle::offline());
    seed_demo_library(&mut s);
    let ids: Vec<u32> = s.library.iter().map(|t| t.id).collect();
    let a = ids[0];
    let seed_a = generated_seed_for_track(&s, a);
    let b = ids
        .iter()
        .copied()
        .find(|&i| generated_seed_for_track(&s, i) != seed_a)
        .expect("a different-album track");
    s.now_playing_id = Some(a);
    tick_np_crossfade(&mut s, 1.0); // settle on a

    // Change to b, but b's cover has NOT decoded: the fade HOLDS at 0 (old cover stays on top).
    s.now_playing_id = Some(b);
    s.np_cover_ready.set(false);
    assert!(
        tick_np_crossfade(&mut s, 0.05),
        "keeps waking while it holds"
    );
    assert_eq!(
        s.np_cover_fade, 0.0,
        "the old cover holds; it never fades out into a dark, undecoded new cover"
    );
    assert_eq!(
        s.np_cover_prev,
        Some(a),
        "the old cover is still the one shown"
    );

    // Once b's cover has a tier, the crossfade runs.
    s.np_cover_ready.set(true);
    tick_np_crossfade(&mut s, 0.05);
    assert!(
        s.np_cover_fade > 0.0,
        "the crossfade runs once the incoming cover is ready: {}",
        s.np_cover_fade
    );
}

/// Regression (bug a + b): two ARTED tracks of ONE album now resolve to a single durable
/// `AlbumCover` key (via [`album_ref`](soul_player_host::TrackView::album_ref)), so skipping between
/// them HOLDS the hero -- no re-decode, no fade, an instant cache hit -- instead of re-loading one
/// shared album picture per track. (They formerly keyed per track id and needlessly re-faded.)
#[test]
fn arted_tracks_sharing_an_album_hold_the_hero_cover() {
    use crate::state_ops::tick_np_crossfade;
    let arted = |id: u32| TrackView {
        id,
        artist: Some(std::sync::Arc::from("Black Country, New Road")),
        album: Some(std::sync::Arc::from("Live at Bush Hall")),
        album_key: 10, // SAME album ...
        album_ref: Some(soul_player_host::AlbumUidRef {
            source_uid: 1,
            album_uid: 10, // ... SAME durable album identity -> one AlbumCover key
        }),
        has_art: true,
        ..Default::default()
    };
    let mut s = State::new(PlayerHandle::offline());
    s.library = vec![arted(1), arted(2)];

    s.now_playing_id = Some(1);
    tick_np_crossfade(&mut s, 1.0); // settle on track 1
    assert_eq!(s.np_cover_shown, Some(1));

    // Jump to another track of the SAME album: both request the one shared AlbumCover, so the hero
    // holds its decoded cache hit (only the text follows `now_playing_id`).
    s.now_playing_id = Some(2);
    assert!(
        !tick_np_crossfade(&mut s, 0.01),
        "same-album arted tracks share one AlbumCover; the hero holds (no animation)"
    );
    assert_eq!(
        s.np_cover_shown,
        Some(1),
        "the shared album cover is HELD (no re-decode blink)"
    );
    assert_eq!(s.np_cover_prev, None, "no crossfade for one shared cover");
}

/// Two ARTED tracks in DIFFERENT albums resolve to different `AlbumCover` keys, so the hero
/// cross-dissolves between them (the counterpart to the same-album hold above).
#[test]
fn arted_tracks_in_different_albums_swap_the_hero_cover() {
    use crate::state_ops::tick_np_crossfade;
    let arted = |id: u32, album_uid: u32, album: &str| TrackView {
        id,
        album: Some(std::sync::Arc::from(album)),
        album_key: album_uid,
        album_ref: Some(soul_player_host::AlbumUidRef {
            source_uid: 1,
            album_uid,
        }),
        has_art: true,
        ..Default::default()
    };
    let mut s = State::new(PlayerHandle::offline());
    s.library = vec![arted(1, 10, "First"), arted(2, 20, "Second")];
    s.now_playing_id = Some(1);
    tick_np_crossfade(&mut s, 1.0);
    assert_eq!(s.np_cover_shown, Some(1));
    s.now_playing_id = Some(2);
    tick_np_crossfade(&mut s, 0.01);
    assert_eq!(
        s.np_cover_shown,
        Some(2),
        "different albums have different covers; the hero swaps"
    );
    assert_eq!(s.np_cover_prev, Some(1), "the old cover crossfades out");
}

/// Two ARTED tracks of ONE album on an EPHEMERAL source (`source_uid == 0`, no durable `album_ref`)
/// route to distinct per-track `TrackCover(id)`s, yet they show the SAME album cover, so the hero
/// still HOLDS: `np_covers_match`'s same-`album_key` fallback catches them even though their
/// requests differ. (Regression guard for a scan/drop-in library re-fading on every same-album skip.)
#[test]
fn arted_tracks_without_album_identity_still_hold_the_hero_cover() {
    use crate::state_ops::tick_np_crossfade;
    let arted = |id: u32| TrackView {
        id,
        album: Some(std::sync::Arc::from("Live at Bush Hall")),
        album_key: 10, // SAME album, but album_ref is None (ephemeral) -> per-track TrackCover
        has_art: true,
        ..Default::default()
    };
    let mut s = State::new(PlayerHandle::offline());
    s.library = vec![arted(1), arted(2)];
    s.now_playing_id = Some(1);
    tick_np_crossfade(&mut s, 1.0);
    assert_eq!(s.np_cover_shown, Some(1));
    s.now_playing_id = Some(2);
    assert!(
        !tick_np_crossfade(&mut s, 0.01),
        "same-album tracks share one cover even without album_ref; the hero holds (no animation)"
    );
    assert_eq!(
        s.np_cover_shown,
        Some(1),
        "the shared album cover is held (no re-decode blink)"
    );
    assert_eq!(
        s.np_cover_prev, None,
        "no crossfade for one shared album cover"
    );
}

/// Two ART-LESS tracks of the SAME album show the SAME generated gradient, so the hero is correctly
/// HELD (no crossfade) when skipping between them: the counterpart to the per-track-art case above.
#[test]
fn art_less_tracks_of_one_album_hold_the_hero_cover() {
    use crate::state_ops::tick_np_crossfade;
    let art_less = |id: u32| TrackView {
        id,
        artist: Some(std::sync::Arc::from("Some Artist")),
        album: Some(std::sync::Arc::from("Untitled")),
        album_key: 7,
        has_art: false, // both fall back to the album's generated gradient
        ..Default::default()
    };
    let mut s = State::new(PlayerHandle::offline());
    s.library = vec![art_less(1), art_less(2)];
    s.now_playing_id = Some(1);
    tick_np_crossfade(&mut s, 1.0);
    assert_eq!(s.np_cover_shown, Some(1));
    s.now_playing_id = Some(2);
    tick_np_crossfade(&mut s, 0.01);
    assert_eq!(
        s.np_cover_shown,
        Some(1),
        "art-less same-album tracks share one gradient; the hero holds"
    );
    assert_eq!(s.np_cover_prev, None, "no crossfade for the same cover");
}

/// Cross-surface cache reuse (bug b): every track of one arted album resolves to the SAME
/// `AlbumCover` request, so the Now Playing hero, the album detail hero, the grid card, the track
/// rows and the full-screen viewer all key the cache identically. A cover decoded on one surface is
/// an instant cache HIT on the next, and only one thumb is stored per album (not one per track id).
#[test]
fn arted_album_tracks_share_one_cover_request_across_surfaces() {
    use crate::media::MediaRequest;
    use crate::views::player::cover_request;
    let arted = |id: u32| TrackView {
        id,
        album: Some(std::sync::Arc::from("OK Computer")),
        album_key: 42,
        album_ref: Some(soul_player_host::AlbumUidRef {
            source_uid: 7,
            album_uid: 42,
        }),
        has_art: true,
        ..Default::default()
    };
    let mut s = State::new(PlayerHandle::offline());
    s.library = vec![arted(1), arted(2), arted(3)];
    let r1 = cover_request(&s, 1);
    assert_eq!(
        r1,
        MediaRequest::AlbumCover {
            source_uid: 7,
            album_uid: 42,
        },
        "an arted track routes through its album's durable cover key"
    );
    assert_eq!(
        cover_request(&s, 2),
        r1,
        "every track of the album shares ONE request ..."
    );
    assert_eq!(
        cover_request(&s, 3),
        r1,
        "... so all surfaces hit one cache entry"
    );
}

/// `cover_request` routing: an art-less LOCAL track goes straight to its seeded `Generated` gradient
/// (no probe decode), and an arted track with no durable album identity (ephemeral `source_uid == 0`)
/// falls back to the per-track `TrackCover`.
#[test]
fn cover_request_routes_art_less_to_generated_and_ephemeral_to_track_cover() {
    use crate::media::MediaRequest;
    use crate::views::player::{cover_request, generated_seed_for_track};
    let mut s = State::new(PlayerHandle::offline());
    s.library = vec![
        TrackView {
            id: 1,
            album: Some(std::sync::Arc::from("Untitled")),
            album_key: 1,
            has_art: false, // local art-less -> Generated, no probe
            ..Default::default()
        },
        TrackView {
            id: 2,
            album: Some(std::sync::Arc::from("Bootleg")),
            album_key: 2,
            has_art: true, // arted, but album_ref is None (ephemeral) -> TrackCover
            ..Default::default()
        },
    ];
    assert_eq!(
        cover_request(&s, 1),
        MediaRequest::Generated(generated_seed_for_track(&s, 1).unwrap()),
        "art-less local track -> seeded generated gradient"
    );
    assert_eq!(
        cover_request(&s, 2),
        MediaRequest::TrackCover(2),
        "arted ephemeral track (no album_ref) -> per-track cover"
    );
}

/// A user-set custom album cover ("Edit Artwork") must win on EVERY track-id-driven surface (the
/// queue, the track rows, the Now Playing bar + hero, the cover viewer), not only the album page:
/// `cover_request` routes the track through its album's one `MediaRequest::Custom` key when a
/// custom cover is present, so a cover decoded on one surface is a cache HIT on the next. This is
/// issue #721 ("edited album cover doesnt show in queue"). The custom cover wins even when the
/// album's tracks are themselves art-LESS (the reported case: "albums with no cover image"), so the
/// custom check precedes the art-less -> `Generated` short-circuit.
#[test]
fn cover_request_routes_a_custom_album_cover_to_the_custom_key_on_every_surface() {
    use crate::covers::AlbumIdentity;
    use crate::media::MediaRequest;
    use crate::media::store_wrapper::custom_stem;
    use crate::views::detail_page::entity_of_album;
    use crate::views::player::cover_request;

    // Two tracks of ONE durable album: track 1 is art-LESS (the #721 case), track 2 is arted.
    let track = |id: u32, has_art: bool| TrackView {
        id,
        album: Some(std::sync::Arc::from("Hand-Drawn Covers")),
        album_key: 9,
        album_ref: Some(soul_player_host::AlbumUidRef {
            source_uid: 7,
            album_uid: 9,
        }),
        has_art,
        ..Default::default()
    };
    let mut s = State::new(PlayerHandle::offline());
    s.library = vec![track(1, false), track(2, true)];

    let entity = entity_of_album(&AlbumIdentity::Uid {
        source_uid: 7,
        album_uid: 9,
    });

    // No custom cover yet: unchanged routing -- the art-less track falls to its seeded gradient,
    // the arted one to the album's shared `AlbumCover` key.
    assert!(
        matches!(cover_request(&s, 1), MediaRequest::Generated(_)),
        "art-less track with no custom cover -> seeded generated gradient"
    );
    assert_eq!(
        cover_request(&s, 2),
        MediaRequest::AlbumCover {
            source_uid: 7,
            album_uid: 9,
        },
        "arted track with no custom cover -> the album's shared cover key"
    );

    // The user edits the album cover: now BOTH tracks route to the one `Custom` key -- the art-less
    // one included, because the custom check runs BEFORE the art-less short-circuit.
    s.media.note_present_for_test(custom_stem(&entity));
    let want = MediaRequest::Custom(entity);
    assert_eq!(
        cover_request(&s, 1),
        want,
        "an art-less track of a custom-covered album shows the edited cover (#721)"
    );
    assert_eq!(
        cover_request(&s, 2),
        want,
        "every track of the album shares ONE Custom key across surfaces"
    );
}

/// Every existing track gets a generated-cover seed, so an art-less track shows our generated
/// gradient rather than the bare music-note placeholder: an album/artist seeds it (shared across
/// the album), and a track with NO album/artist/title at all still gets a stable id-derived seed.
#[test]
fn an_art_less_track_always_has_a_generated_cover_seed() {
    use crate::views::player::generated_seed_for_track;
    let mut s = State::new(PlayerHandle::offline());
    // A track stripped of ALL text metadata: previously this yielded `None` (-> music-note tile).
    let mut bare = album_track(1, "x");
    bare.album = None;
    bare.artist = None;
    bare.title = None;
    // A second bare track with a different id gets a DISTINCT gradient (its own seed).
    let mut bare2 = album_track(2, "y");
    bare2.album = None;
    bare2.artist = None;
    bare2.title = None;
    s.library = vec![bare, bare2];
    assert!(
        generated_seed_for_track(&s, 1).is_some(),
        "a track with no album/artist/title still gets a generated-cover seed",
    );
    assert_ne!(
        generated_seed_for_track(&s, 1),
        generated_seed_for_track(&s, 2),
        "two metadata-less tracks get distinct id-derived gradients",
    );
    assert!(
        generated_seed_for_track(&s, 999).is_none(),
        "a nonexistent track id has no seed (nothing to show)",
    );
}

/// Mid-fade, the page draws BOTH covers: the new one (`np-cover-cur`) and the outgoing one
/// (`np-cover-prev`) fading out over it, so the change reads as a cross-dissolve, not a cut.
#[test]
fn now_playing_draws_both_covers_during_a_crossfade() {
    let env = Env {
        system_dark: true,
        scale: 1.0,
    };
    let _locale = config::use_test_locale("en");
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_width = 240.0;
    s.sidebar_collapsed = false;
    seed_demo_library(&mut s);
    scene_now_playing(&mut s);
    let a = s
        .now_playing_id
        .expect("the scene seeds a now-playing track");
    let b = s
        .library
        .iter()
        .map(|t| t.id)
        .find(|&i| i != a)
        .expect("the demo library has a second track");
    // Put the crossfade explicitly mid-way (small fade so a poll step can't finish it this frame).
    s.np_cover_prev = Some(a);
    s.np_cover_shown = Some(b);
    s.np_cover_fade = 0.2;

    let mut rt = Runtime::new(s, view, (1600.0, 900.0), env);
    rt.frame(0.0);
    let cur = rt.presented("np-cover-cur");
    let prev = rt.presented("np-cover-prev");
    assert!(
        cur.is_some() && prev.is_some(),
        "both the new (cur) and outgoing (prev) covers draw mid-crossfade: cur={cur:?} prev={prev:?}"
    );
    // The outgoing cover is partway faded out (opacity strictly between 0 and 1).
    let prev_op = prev.unwrap().1;
    assert!(
        prev_op > 0.0 && prev_op < 1.0,
        "the outgoing cover is mid-fade, opacity {prev_op}"
    );
}

/// Repro for "the artists grid is glitchy and constantly moving". The same missing
/// `min_w(0)` lets the grid's own width feed back into the width it is measured at,
/// so the layout never converges and the cards jitter frame to frame. At a FIXED
/// window size and no state change, the grid must be perfectly still.
#[test]
fn the_artists_grid_is_stable_at_rest() {
    let env = Env {
        system_dark: true,
        scale: 1.0,
    };
    let _locale = config::use_test_locale("en"); // deterministic + no locale race
    let mut s = State::new(PlayerHandle::offline());
    seed_demo_library(&mut s);
    s.route = Route::Artists;
    let mut rt = Runtime::new(s, view, (1400.0, 900.0), env);
    for _ in 0..4 {
        rt.frame(0.0); // settle
    }
    let before = rt
        .presented("artist-0")
        .map(|(r, _)| [r[0].round(), r[1].round(), r[2].round()]);
    for _ in 0..8 {
        rt.frame(0.0); // more frames at the SAME size, nothing should move
    }
    let after = rt
        .presented("artist-0")
        .map(|(r, _)| [r[0].round(), r[1].round(), r[2].round()]);
    assert!(before.is_some(), "the first artist card renders");
    assert_eq!(
        before, after,
        "the artists grid is not at rest, the first card moved from {before:?} to {after:?} \
             over 8 idle frames (an oscillating width-measurement feedback loop)"
    );
}

/// The Artists grid must reflow on resize-down just like Albums (same browse chain,
/// same `min_w(0)` fix), not stay stuck at the old wide width and overflow.
#[test]
fn shrinking_the_window_reflows_the_artist_grid() {
    let env = Env {
        system_dark: true,
        scale: 1.0,
    };
    let _locale = config::use_test_locale("en"); // deterministic + no locale race
    let mut s = State::new(PlayerHandle::offline());
    seed_demo_library(&mut s);
    s.route = Route::Artists;
    let mut rt = Runtime::new(s, view, (2000.0, 1000.0), env);
    rt.frame(0.0);
    rt.frame(0.0);
    let narrow = 1000.0_f32;
    rt.set_viewport((narrow, 1000.0), 1.0);
    rt.frame(0.0);
    rt.frame(0.0);
    let mut max_card_right = 0.0f32;
    for slot in 0..8 {
        if let Some((r, op)) = rt.presented(&format!("artist-{slot}"))
            && op > 0.01
        {
            max_card_right = max_card_right.max(r[0] + r[2]);
        }
    }
    assert!(max_card_right > 0.0, "artist cards render after the resize");
    assert!(
        max_card_right <= narrow + 1.0,
        "after shrinking to {narrow}pt the artist grid overflows (a card reaches \
             {max_card_right}pt), it must reflow to the narrower window"
    );
}

/// Comprehensive net: after the window shrinks, NOTHING on any browse page may run
/// off the window horizontally (reuses `horizontal_overflows`, which checks every
/// drawn element, cards, the title band, the `_ [] X` controls, text). Before the
/// `min_w(0)` fix the grid's min-content held the whole app open at the old width,
/// so dozens of elements overflowed the narrower window. Sweeps all four grid pages.
#[test]
fn browse_pages_do_not_overflow_the_window_after_it_shrinks() {
    let env = Env {
        system_dark: true,
        scale: 1.0,
    };
    let _locale = config::use_test_locale("en"); // deterministic + no locale race
    let routes = [
        ("albums", Route::Albums),
        ("artists", Route::Artists),
        ("genres", Route::Genres),
        ("playlists", Route::Playlists),
    ];
    let narrow = 900.0_f32;
    let mut failures = Vec::new();
    for (name, route) in routes {
        let mut s = State::new(PlayerHandle::offline());
        seed_demo_library(&mut s);
        s.route = route;
        let mut rt = Runtime::new(s, view, (2000.0, 1000.0), env);
        rt.frame(0.0);
        rt.frame(0.0); // settle wide
        rt.set_viewport((narrow, 1000.0), 1.0); // drag the window smaller
        rt.frame(0.0);
        rt.frame(0.0); // settle narrow
        for bad in horizontal_overflows(&rt, narrow) {
            failures.push(format!("[{name} shrunk to {narrow}pt] {bad}"));
        }
    }
    assert!(
        failures.is_empty(),
        "elements overflow the window after resize-down:\n{}",
        failures.join("\n")
    );
}

/// The browse grids must show a scrollbar thumb when the grid overflows (they now
/// reuse `scrollbar::attach_managed`, same as the Tracks list, before, the grids
/// scrolled but drew no bar). Covers albums + artists, which the seeded demo library
/// fills past a short viewport. Mirrors `library_scroll_shows_a_scrollbar_thumb…`,
/// including the live waker the Live-bound thumb rect needs to land.
#[test]
fn browse_grids_show_a_scrollbar_thumb_when_they_overflow() {
    let env = Env {
        system_dark: true,
        scale: 1.0,
    };
    let _locale = config::use_test_locale("en"); // deterministic + no locale race
    for (route, bar_key) in [
        (Route::Albums, "albums-scrollbar"),
        (Route::Artists, "artists-scrollbar"),
    ] {
        let mut s = State::new(PlayerHandle::offline());
        seed_demo_library(&mut s);
        s.route = route;
        // A short window so the seeded grid overflows vertically and must scroll.
        let mut rt = Runtime::new(s, view, (1100.0, 300.0), env);
        rt.set_live_waker(std::sync::Arc::new(|| {}));
        rt.frame(0.0);
        rt.frame(0.0);
        let (thumb, _) = rt
            .presented(bar_key)
            .unwrap_or_else(|| panic!("{bar_key} thumb lays out over the overflowing grid"));
        assert!(
            thumb[3] > 0.0,
            "{bar_key} must have height when the grid overflows, got {thumb:?}"
        );
    }
}

/// The genre Filters chips must WRAP to fit the window and show in full, at both a
/// desktop and a mobile width, not run off one line (desktop) or get clipped by a
/// too-short reveal panel (mobile). Uses a library spanning many genres so the chips
/// must wrap to several rows.
#[test]
fn genre_filter_chips_wrap_and_stay_visible_on_desktop_and_mobile() {
    const N_GENRES: usize = 24; // matches scene_albums_filters
    // Hold the locale lock across the whole test (it pins "en" for a deterministic
    // layout AND keeps this test from racing the locale-string assertions).
    let _locale = config::use_test_locale("en");
    let env = Env {
        system_dark: true,
        scale: 1.0,
    };
    for (label, w, h) in [("desktop", 1440.0_f32, 900.0_f32), ("mobile", 460.0, 840.0)] {
        let mut s = State::new(PlayerHandle::offline());
        scene_albums_filters(&mut s); // many genres, Filters open, mobile content shown
        let mut rt = Runtime::new(s, view, (w, h), env);
        rt.frame(0.0);
        rt.frame(0.0); // settle the reveal-panel height

        // The reveal panel that holds the chips, it must be tall enough to contain
        // every row (the mobile bug pinned it to a too-short measured height).
        let (panel, _) = rt
            .presented("albums-genre-chips-reveal")
            .expect("the Filters chip panel renders when open");
        let panel_bottom = panel[1] + panel[3];
        let chips: Vec<_> = rt
            .elements()
            .into_iter()
            .filter(|e| {
                e.key
                    .as_deref()
                    .is_some_and(|k| k.starts_with("albums-genre-chip-"))
            })
            .map(|e| (e.key.clone(), e.rect))
            .collect();
        assert_eq!(
            chips.len(),
            N_GENRES,
            "{label}: all {N_GENRES} genre chips lay out, got {}",
            chips.len()
        );
        for (key, rect) in &chips {
            let [x, y, cw, ch] = *rect;
            // (a) within the window horizontally (no one-line overflow).
            assert!(
                x >= -1.0 && x + cw <= w + 1.0,
                "{label}: chip {key:?} runs off the window (rect {rect:?}, window {w})"
            );
            // (b) inside the reveal panel vertically (not clipped below it).
            assert!(
                y + ch <= panel_bottom + 1.0,
                "{label}: chip {key:?} (bottom {}) is clipped below the Filters panel \
                     (bottom {panel_bottom})",
                y + ch
            );
        }
        // (c) the chips are spaced off the grid, the first album card sits clearly
        // below the lowest chip, not flush against it.
        let lowest_chip_bottom = chips
            .iter()
            .map(|(_, r)| r[1] + r[3])
            .fold(0.0_f32, f32::max);
        let (card, _) = rt
            .presented("album-0")
            .expect("the first album card renders below the filters");
        assert!(
            card[1] >= lowest_chip_bottom + 4.0,
            "{label}: the album grid butts against the filter chips (card top {}, chips \
                 bottom {lowest_chip_bottom})",
            card[1]
        );
        // (d) the grid scroll area keeps real height below the filters, a 0 pt-tall
        // scroll (a `.grow()` in an unbounded column) would hide the whole grid.
        let (scroll, _) = rt
            .presented("albums-scroll")
            .expect("the albums scroll area renders");
        assert!(
            scroll[3] > 50.0,
            "{label}: the albums scroll area is only {:.0}pt tall below the open filters \
                 (grid hidden)",
            scroll[3]
        );
    }
}

/// The responsivity net: EVERY page must contain itself horizontally, nothing runs
/// off or is clipped, at a sweep of desktop widths, at mobile widths, AND after a
/// live resize-DOWN from wide to narrow (the path the `min_w(0)` fixes address, where
/// a stale wide layout would otherwise overflow the shrunk window). Reuses
/// `horizontal_overflows` (checks every drawn element) over a seeded library so the
/// grids, lists and detail pages all have real content. Collects ALL offenders into
/// one report so a regression names every page + width it breaks at.
#[test]
fn every_page_is_responsive_across_widths_and_on_resize_down() {
    let _locale = config::use_test_locale("en");
    let env = Env {
        system_dark: true,
        scale: 1.0,
    };
    // (label, setup), each setup builds a fully-populated State for that page.
    type Page = (&'static str, fn(&mut State));
    let pages: &[Page] = &[
        ("home", |s| {
            seed_demo_library(s);
            s.route = Route::Home;
        }),
        ("library", |s| {
            seed_demo_library(s);
            s.route = Route::Library;
        }),
        ("albums", |s| {
            seed_demo_library(s);
            s.route = Route::Albums;
        }),
        ("albums-filters", scene_albums_filters),
        ("artists", |s| {
            seed_demo_library(s);
            s.route = Route::Artists;
        }),
        ("genres", |s| {
            seed_demo_library(s);
            s.route = Route::Genres;
        }),
        ("playlists", |s| {
            seed_demo_library(s);
            s.route = Route::Playlists;
        }),
        ("album-detail", scene_album_detail),
        ("cover-viewer", scene_cover_viewer),
        ("artist-detail", scene_artist_detail),
        ("genre-detail", scene_demo_genre),
        ("playlist-detail", scene_playlist_detail),
        ("playlist-edit", scene_playlist_edit),
        ("settings", |s| {
            s.route = Route::Settings;
        }),
    ];
    // Desktop range (down to just above the mobile breakpoint) and mobile range.
    let desktop = [1920.0_f32, 1440.0, 1100.0, 820.0, 700.0];
    // 320 is the old iPhone SE / smallest mainstream phone (the resize floor).
    let mobile = [600.0_f32, 480.0, 360.0, 320.0];
    let mut failures = Vec::new();

    for (label, setup) in pages {
        for &w in &desktop {
            let mut s = State::new(PlayerHandle::offline());
            setup(&mut s);
            let mut rt = Runtime::new(s, view, (w, 900.0), env);
            rt.frame(0.0);
            rt.frame(0.0);
            for bad in horizontal_overflows(&rt, w) {
                failures.push(format!("[{label} @ {w:.0}pt] {bad}"));
            }
        }
        for &w in &mobile {
            let mut s = State::new(PlayerHandle::offline());
            setup(&mut s);
            s.mobile_show_content = true; // show the page, not the mobile menu
            let mut rt = Runtime::new(s, view, (w, 900.0), env);
            rt.frame(0.0);
            rt.frame(0.0);
            for bad in horizontal_overflows(&rt, w) {
                failures.push(format!("[{label} @ {w:.0}pt mobile] {bad}"));
            }
        }
        // Live resize-DOWN: open wide, then shrink in steps (stays on desktop so the
        // test isolates grid/content reflow from the desktop↔mobile shell swap).
        let mut s = State::new(PlayerHandle::offline());
        setup(&mut s);
        let mut rt = Runtime::new(s, view, (1920.0, 900.0), env);
        rt.frame(0.0);
        rt.frame(0.0);
        for &w in &[1440.0_f32, 1100.0, 820.0, 700.0] {
            rt.set_viewport((w, 900.0), 1.0);
            rt.frame(0.0);
            rt.frame(0.0);
            for bad in horizontal_overflows(&rt, w) {
                failures.push(format!("[{label} resized 1920->{w:.0}pt] {bad}"));
            }
        }
    }

    assert!(
        failures.is_empty(),
        "{} responsivity overflow(s) across pages/widths:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn prewarm_only_in_shared_mode_with_a_library() {
    // Pre-warm opens the output device at startup so the first play is instant. That's a
    // pure win in SHARED mode, but in WASAPI EXCLUSIVE mode the device is
    // one-client-per-device: opening it before the user plays would seize the DAC from
    // other apps the moment the app launches. So pre-warm only when a library exists AND
    // output is shared; an exclusive user's device opens on their first play.
    assert!(
        should_prewarm(false, false),
        "non-empty library + shared → pre-warm"
    );
    assert!(
        !should_prewarm(false, true),
        "exclusive → do NOT seize the one-client device at startup"
    );
    assert!(
        !should_prewarm(true, false),
        "empty library → nothing to pre-warm"
    );
    assert!(!should_prewarm(true, true), "empty + exclusive → no");
}

fn testdata_dir() -> PathBuf {
    // app -> repo-root/testdata
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../testdata")
}

/// Cold launch, no library: the empty-state's Open Folder button
/// (`views::library::track_list`) is the only entry point, so it must be
/// findable headlessly, `Runtime::new` + `rt.frame` + `rt.find`, the
/// Rust-level harness `examples/hello`'s own test module uses
/// (cheat-sheet §8). This is the `app` head's whole
/// headless-testable claim, proven with no window and no device.
#[test]
fn empty_library_points_to_sources() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(
        State::new(PlayerHandle::offline()),
        view,
        (1100.0, 720.0),
        env,
    );
    rt.frame(0.0);
    assert!(
        rt.find("go-to-sources").is_some(),
        "an empty library routes the user to Sources"
    );
    assert!(
        rt.find("open-folder").is_none(),
        "the single-folder Open Folder button is gone"
    );
}

/// Pressing the empty-state "Add source" button must land the user on the Music
/// Data tab (where sources are actually added), not merely on Settings at
/// whatever tab was last open, matching the title-bar's "open sources settings".
#[test]
fn add_source_button_opens_the_music_data_tab() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(
        State::new(PlayerHandle::offline()),
        view,
        (1100.0, 720.0),
        env,
    );
    // Start on a DIFFERENT settings tab, so the assertion proves the button
    // actively selects Music Data rather than coasting on the default tab.
    rt.state.settings_tab = SettingsTab::Appearance;
    rt.frame(0.0);
    click_key(&mut rt, "go-to-sources");
    assert!(
        matches!(rt.state.route, Route::Settings),
        "Add source navigates into Settings"
    );
    assert_eq!(
        rt.state.settings_tab,
        SettingsTab::MusicData,
        "Add source selects the Music Data (sources) tab, not the last-used tab"
    );
}

/// A running scan paints the title-bar activity widget; a wide window shows the
/// full set (icon + label + bar + count).
#[test]
fn scan_progress_shows_the_titlebar_activity_widget() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = State::new(PlayerHandle::offline());
    s.scan_progress = Some(ScanProgress {
        phase: soul_player_host::ScanPhase::Extracting,
        done: 1024,
        total: 1210,
    });
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    // Two frames: the second reads the band's committed width, so the
    // responsive branch sees the real desktop band (window − sidebar), not
    // the first-frame fallback.
    rt.frame(0.0);
    rt.frame(0.0);
    assert!(
        rt.find("titlebar-scan").is_some(),
        "the activity widget shows while a scan runs"
    );
    assert!(rt.find("titlebar-scan-icon").is_some(), "icon present");
    assert!(
        rt.find("titlebar-scan-label").is_some(),
        "wide window shows the phase label"
    );
    assert!(
        rt.find("titlebar-scan-bar").is_some(),
        "progress bar present"
    );
    assert!(
        rt.find("titlebar-scan-count").is_some(),
        "done/total count present"
    );
}

/// During discovery the total is still unknown (0): a determinate bar would read
/// as stuck-empty and the count would print a confusing "0 / 0". Show neither -
/// just the breathing working icon - until there is a real fraction.
#[test]
fn a_scan_with_an_unknown_total_shows_no_determinate_bar_or_zero_count() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = State::new(PlayerHandle::offline());
    s.scan_progress = Some(ScanProgress {
        phase: soul_player_host::ScanPhase::Discovering,
        done: 0,
        total: 0,
    });
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    rt.frame(0.0);
    assert!(
        rt.find("titlebar-scan-icon").is_some(),
        "the working icon still shows while discovering"
    );
    assert!(
        rt.find("titlebar-scan-bar").is_none(),
        "no determinate bar before the total is known"
    );
    assert!(
        rt.find("titlebar-scan-count").is_none(),
        "no confusing '0 / 0' count"
    );
}

/// The "needs review" badge is held at 0 while a scan is in flight: the partial,
/// not-yet-resolved library would otherwise flash a wrong count. It reappears once
/// the scan settles.
#[test]
fn the_needs_review_count_is_held_while_a_scan_runs() {
    use soul_player_host::{TrackView, field_bits};
    let mut s = State::new(PlayerHandle::offline());
    s.library = vec![TrackView {
        audio_key: 1,
        title: Some("T".into()),
        artist: Some("A".into()),
        album: Some("Al".into()),
        inferred: field_bits::TITLE,
        ..Default::default()
    }];
    assert_eq!(
        s.needs_review_count(),
        1,
        "settled: the inferred track counts"
    );
    s.scan_progress = Some(ScanProgress {
        phase: soul_player_host::ScanPhase::Extracting,
        done: 1,
        total: 10,
    });
    assert_eq!(
        s.needs_review_count(),
        0,
        "held at 0 while the library is still filling"
    );
    s.scan_progress = None;
    assert_eq!(
        s.needs_review_count(),
        1,
        "counts again once the scan settles"
    );
}

/// Linux has no native window controls under a Rune custom titlebar (Rune
/// places them on macOS/Windows only), and on Wayland, where a tiling
/// compositor draws no titlebar at all, that left the window with NO way to
/// minimize, maximize or close from the UI. The band must draw its own.
///
/// Clicking each one (rather than only asserting it exists) is the point:
/// the buttons sit INSIDE the `.window_drag()` strip, so the real risk is
/// that the drag region swallows the press and the button is inert. A click
/// that lands and runs its handler proves the child kept its press.
#[cfg(target_os = "linux")]
#[test]
fn linux_draws_working_caption_buttons_in_the_titlebar() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let s = State::new(PlayerHandle::offline());
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    // Two frames: the band's responsive branch reads its own committed
    // width from the previous frame (same reason the scan-widget test does).
    rt.frame(0.0);
    rt.frame(0.0);

    for key in ["caption-min", "caption-max", "caption-close"] {
        let at = rt
            .find(key)
            .unwrap_or_else(|| panic!("{key} should be drawn on Linux"));
        assert!(
            at.0 > 900.0,
            "{key} should sit in the band's trailing edge, found at x={}",
            at.0
        );
        // Drives a full move/down/up at the button and re-renders. The
        // window request itself goes to the run loop, which a headless
        // Runtime has no view of, so this asserts the press is RECEIVED,
        // not that the window minimized.
        click_key(&mut rt, key);
    }
}

/// The app-drawn caption button must RE-LABEL itself while maximized, not
/// just redraw: "Maximize" announced by a button that will restore is the
/// same defect as the frozen glyph, and it is the half a screen-reader user
/// actually hits. Exercises the real wiring through the view, unlike
/// `titlebar`'s unit tests of the two pure helpers.
#[cfg(target_os = "linux")]
#[test]
fn the_maximize_button_relabels_itself_while_maximized() {
    let _locale = config::use_test_locale("en");
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let label_of = |maximized: bool| -> String {
        let mut s = populated_state();
        s.maximized = maximized;
        let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(0.0);
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("caption-max"))
            .and_then(|e| e.label)
            .unwrap_or_else(|| panic!("caption-max should carry a label (maximized={maximized})"))
    };
    assert_eq!(
        label_of(false),
        "Maximize",
        "a normal window offers maximize"
    );
    assert_eq!(
        label_of(true),
        "Restore",
        "a maximized window offers restore"
    );
}

/// With no scan in flight the widget is absent (the title bar is the plain band).
#[test]
fn no_scan_hides_the_titlebar_activity_widget() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let s = State::new(PlayerHandle::offline()); // scan_progress defaults to None
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(
        rt.find("titlebar-scan").is_none(),
        "no activity widget when nothing is scanning"
    );
}

/// At the smallest widths the widget collapses to just the animated icon, the
/// label, bar, and count drop as the window narrows.
#[test]
fn narrow_window_collapses_activity_to_icon_only() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = State::new(PlayerHandle::offline());
    s.scan_progress = Some(ScanProgress {
        phase: soul_player_host::ScanPhase::Extracting,
        done: 10,
        total: 100,
    });
    let mut rt = Runtime::new(s, view, (360.0, 720.0), env);
    // Two frames: the second reads the first's committed band width, so the
    // width-responsive branch sees the real (narrow) band, not the fallback.
    // At 360 the window is mobile, so the band spans the whole width.
    rt.frame(0.0);
    rt.frame(0.0);
    assert!(
        rt.find("titlebar-scan-icon").is_some(),
        "the pulsing icon survives at the smallest width"
    );
    assert!(
        rt.find("titlebar-scan-label").is_none(),
        "the label drops when narrow"
    );
    assert!(
        rt.find("titlebar-scan-bar").is_none(),
        "the bar drops when narrow"
    );
    assert!(
        rt.find("titlebar-scan-count").is_none(),
        "the count drops at the smallest width"
    );
}

/// A finished scan retires the widget: once the scan completes, `scan_progress`
/// clears (the host's terminal `None`, mirrored here by `apply_watch`, the
/// WatchUpdate path) and the widget, shown mid-scan, disappears. Guards the
/// "doesn't hide after the scan finishes" regression.
#[test]
fn a_finished_scan_retires_the_activity_widget() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = State::new(PlayerHandle::offline());
    s.scan_progress = Some(ScanProgress {
        phase: soul_player_host::ScanPhase::Extracting,
        done: 50,
        total: 100,
    });
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(
        rt.find("titlebar-scan").is_some(),
        "the widget shows mid-scan"
    );
    // The scan completes → the WatchUpdate path clears scan_progress.
    rt.update(|s: &mut State, _tx: &mut Tx| apply_watch(s, WatchUpdate::default()));
    rt.frame(0.0);
    assert!(
        rt.find("titlebar-scan").is_none(),
        "a finished scan retires the activity widget"
    );
}

/// The scan widget docks into the title-bar band just left of the trailing
/// Windows caption buttons, the band's own grow-spacer right-aligns it and the
/// caption-glyph cells reserve the trailing gutter, so it never overlaps the
/// controls (nor runs off the leading edge). Swept across window widths AND
/// sidebar widths (the headless equivalent of resizing both): keying the dock off
/// the band's own width (`window − sidebar`) rather than the full window is the
/// whole point, so a wide or collapsed sidebar must not push the widget into the
/// controls. Asserts the widget stays inside the band and clears the gutter.
#[test]
fn activity_widget_clears_the_window_controls_across_widths() {
    use crate::views::sidebar::{DEFAULT_WIDTH, MAX_WIDTH};
    const TRAILING: f32 = 138.0; // Windows caption buttons
    // Narrow desktop pane → default → wide → maximized-ish, each paired with a
    // default, a maxed-out, and a collapsed sidebar. All widths ≥ the mobile
    // breakpoint so the desktop shell (sidebar + band) is in play.
    for width in [760.0_f32, 1100.0, 1400.0, 1920.0] {
        for (sidebar_width, collapsed) in [
            (DEFAULT_WIDTH, false),
            (MAX_WIDTH, false),
            (DEFAULT_WIDTH, true),
        ] {
            let env = Env {
                system_dark: true,
                scale: 2.0,
            };
            let mut s = State::new(PlayerHandle::offline());
            s.sidebar_width = sidebar_width;
            s.sidebar_collapsed = collapsed;
            s.scan_progress = Some(ScanProgress {
                phase: soul_player_host::ScanPhase::Extracting,
                done: 500,
                total: 1000,
            });
            let mut rt = Runtime::new(s, view, (width, 720.0), env);
            let mut insets = rune::ChromeInsets::default();
            insets.trailing = TRAILING;
            insets.height = views::titlebar::HEIGHT;
            rt.set_chrome_insets(insets);
            rt.frame(0.0);
            rt.frame(0.0); // settle the band width → the widget's dock
            let ctx = format!("width={width} sidebar={sidebar_width} collapsed={collapsed}");
            let (scan, _) = rt
                .presented("titlebar-scan")
                .unwrap_or_else(|| panic!("the activity widget renders ({ctx})"));
            let (band, _) = rt
                .presented("titlebar")
                .unwrap_or_else(|| panic!("the title band renders ({ctx})"));
            let band_right = band[0] + band[2];
            let scan_right = scan[0] + scan[2];
            // The band's right edge is the window's right edge (the shell is the
            // trailing column); the widget must end before the caption gutter.
            assert!(
                scan_right <= band_right - TRAILING + 0.5,
                "{ctx}: clears the trailing controls, scan_right={scan_right} band_right={band_right}"
            );
            // …and stay inside the band on the leading side (never over the sidebar).
            assert!(
                scan[0] >= band[0] - 0.5,
                "{ctx}: stays inside the band, scan_left={} band_left={}",
                scan[0],
                band[0]
            );
        }
    }
}

/// Two enabled remotes, both online: the title-bar indicator shows and its
/// status dot reads the healthy/green color (`remote_health_summary`'s
/// `Healthy` case, see `views/titlebar.rs`'s own pure unit tests for the
/// aggregation logic itself, this proves the RENDERED indicator reflects it).
#[test]
fn remote_health_indicator_is_green_when_every_enabled_remote_is_online() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = State::new(PlayerHandle::offline());
    s.sources.push(online_remote_status("http://a.test"));
    s.sources.push(online_remote_status("http://b.test"));
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    rt.frame(0.0);
    assert!(
        rt.find("remote-health-indicator").is_some(),
        "the indicator shows with enabled remotes present"
    );
    let p = theme::night();
    assert_eq!(
        el_info(&rt, "remote-health-dot").fill,
        p.online,
        "every enabled remote online reads as the healthy/green color"
    );
}

/// One online, one offline (both enabled): the indicator reads the
/// partial/amber color.
#[test]
fn remote_health_indicator_is_amber_when_some_enabled_remotes_are_offline() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = State::new(PlayerHandle::offline());
    s.sources.push(online_remote_status("http://a.test"));
    s.sources.push(offline_remote_status("http://b.test"));
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    rt.frame(0.0);
    let p = theme::night();
    assert_eq!(
        el_info(&rt, "remote-health-dot").fill,
        p.warning,
        "a mix of online and offline enabled remotes reads as the partial/amber color"
    );
}

/// Every enabled remote offline: the indicator reads the down/red color.
#[test]
fn remote_health_indicator_is_red_when_every_enabled_remote_is_offline() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = State::new(PlayerHandle::offline());
    s.sources.push(offline_remote_status("http://a.test"));
    s.sources.push(offline_remote_status("http://b.test"));
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    rt.frame(0.0);
    let p = theme::night();
    assert_eq!(
        el_info(&rt, "remote-health-dot").fill,
        p.danger,
        "every enabled remote offline reads as the down/red color"
    );
}

/// No remote sources at all, neither none configured, nor local-only,
/// shows no indicator: there's nothing remote to report health on.
#[test]
fn remote_health_indicator_is_absent_with_no_remote_sources() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let s = State::new(PlayerHandle::offline());
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(
        rt.find("remote-health-indicator").is_none(),
        "no sources at all → no indicator"
    );

    let dir = testdata_dir();
    let mut s2 = State::new(PlayerHandle::offline());
    let up = s2.host.add_folder(&dir).expect("add_folder");
    apply_watch(&mut s2, up);
    let mut rt2 = Runtime::new(s2, view, (1100.0, 720.0), env);
    rt2.frame(0.0);
    assert!(
        rt2.find("remote-health-indicator").is_none(),
        "local-only sources → still no indicator (locals have no health concept)"
    );
}

/// The scan widget and the remote-health indicator are independent and must
/// coexist in the same title-bar dock (the shared `content` row's grow-spacer
/// + gap) rather than one hiding the other.
#[test]
fn scan_widget_and_remote_health_indicator_coexist_in_the_titlebar() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = State::new(PlayerHandle::offline());
    s.sources.push(online_remote_status("http://a.test"));
    s.scan_progress = Some(ScanProgress {
        phase: soul_player_host::ScanPhase::Extracting,
        done: 10,
        total: 100,
    });
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    rt.frame(0.0);
    assert!(
        rt.find("titlebar-scan").is_some(),
        "the scan widget still renders"
    );
    assert!(
        rt.find("remote-health-indicator").is_some(),
        "the remote-health indicator renders alongside it"
    );
}

/// Pressing the indicator opens the popover, which lists EVERY remote (not
/// just the unhealthy ones) with its own status: the online remote's row
/// reads a real latency, the offline one reads the ", " placeholder, and the
/// popover offers a way to jump to Settings → Music Data.
#[test]
fn remote_health_popover_lists_every_remote_with_its_status() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = State::new(PlayerHandle::offline());
    s.sources.push(online_remote_status("http://a.test"));
    s.sources.push(offline_remote_status("http://b.test"));
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    rt.frame(0.0);
    assert!(
        rt.find("remote-health-popover").is_none(),
        "the popover is closed initially"
    );

    click_key(&mut rt, "remote-health-indicator");
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        rt.state.remote_health_open,
        "pressing the indicator opens the popover"
    );
    assert!(
        rt.find("remote-health-popover").is_some(),
        "the popover renders"
    );
    assert!(rt.find("remote-health-row-0").is_some(), "row 0 renders");
    assert!(rt.find("remote-health-row-1").is_some(), "row 1 renders");
    assert_eq!(
        el_info(&rt, "remote-health-row-latency-0").text.as_deref(),
        Some("42ms"),
        "the online remote's row shows a real latency"
    );
    assert_eq!(
        el_info(&rt, "remote-health-row-latency-1").text.as_deref(),
        Some("—"),
        "the offline remote's row shows the dash placeholder"
    );
    assert!(
        rt.find("remote-health-open-settings").is_some(),
        "the popover offers a way to jump to Settings"
    );

    // Jumping to settings closes the popover and routes there.
    click_key(&mut rt, "remote-health-open-settings");
    assert!(matches!(rt.state.route, Route::Settings));
    assert_eq!(rt.state.settings_tab, SettingsTab::MusicData);
    assert!(
        !rt.state.remote_health_open,
        "jumping to settings closes the popover"
    );
}

/// A DISABLED remote still lists in the popover (it's configured, just
/// turned off), it must never silently vanish the way it does from the
/// aggregate indicator's color calculation.
#[test]
fn remote_health_popover_still_lists_a_disabled_remote() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = State::new(PlayerHandle::offline());
    s.sources.push(online_remote_status("http://a.test"));
    let mut disabled = offline_remote_status("http://b.test");
    disabled.enabled = false;
    s.sources.push(disabled);
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    rt.frame(0.0);

    click_key(&mut rt, "remote-health-indicator");
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        rt.find("remote-health-row-1").is_some(),
        "the disabled remote still gets a row"
    );
}

#[test]
fn new_state_starts_on_library_with_no_sources() {
    let s = State::new(PlayerHandle::offline());
    assert!(matches!(s.route, Route::Library));
    assert!(s.sources.is_empty());
}

#[test]
fn new_state_marks_unavailable_restored_roots_offline() {
    let missing = testdata_dir().join("does-not-exist-at-launch");
    let host = PlayerHandle::offline();
    host.set_folders(std::slice::from_ref(&missing)).unwrap();
    let s = State::new(host);
    assert_eq!(s.sources.len(), 1);
    assert_eq!(s.sources[0].path, missing);
    assert!(
        !s.sources[0].available,
        "a restored, currently-unavailable root is offline at launch"
    );
}

#[test]
fn apply_watch_folds_sources_into_state() {
    let mut s = State::new(PlayerHandle::offline());
    assert!(s.sources.is_empty());
    // add_folder scans the committed testdata (real audio) and returns the
    // WatchUpdate the UI folds in.
    let up = s.host.add_folder(&testdata_dir()).expect("add_folder");
    apply_watch(&mut s, up);
    assert_eq!(s.sources.len(), 1);
    assert_eq!(s.sources[0].path, testdata_dir());
    assert!(s.sources[0].enabled && s.sources[0].available);
    assert!(!s.library.is_empty(), "testdata scanned into the library");
}

/// A background loudness-sweep refresh pre-warms the fingerprint-keyed caches a nav reads
/// synchronously (`library_arc`, the no-search `visible_tracks` index), so navigating to
/// Albums / Artists / Tracks WHILE analysis runs is a cache hit rather than an O(library)
/// rebuild on the UI thread. Without the pre-warm, the first nav after each ~2.5 Hz sweep
/// tick paid that rebuild, which is the "usually instant but sometimes lags during analysis"
/// navigation stutter.
#[test]
fn a_loudness_refresh_prewarms_the_nav_caches() {
    let mut s = State::new(PlayerHandle::offline());
    let up = s.host.add_folder(&testdata_dir()).expect("add_folder");
    apply_watch(&mut s, up);
    assert!(!s.library.is_empty(), "testdata scanned into the library");

    // Start from cold fingerprint-keyed caches: a sweep tick's re-fetch moves the fingerprint
    // and invalidates them in production, which is the state a nav would otherwise rebuild.
    *s.library_arc_cache.borrow_mut() = None;
    *s.visible_tracks_cache.borrow_mut() = None;

    // A freshly-analyzed loudness value just landed and the throttle window is open.
    s.loudness_dirty = true;
    s.loudness_last_refresh = None;
    s.refresh_loudness_if_dirty();

    let fp = s.library_fingerprint();
    assert_eq!(
        s.library_arc_cache.borrow().as_ref().map(|(f, _)| *f),
        Some(fp),
        "the loudness refresh pre-warms library_arc, so a nav is a hit not an O(library) rebuild",
    );
    assert_eq!(
        s.visible_tracks_cache.borrow().as_ref().map(|(f, _, _)| *f),
        Some(fp),
        "and pre-warms the no-search Tracks index",
    );
    assert!(
        !s.loudness_dirty,
        "the dirty flag is cleared once the sweep tick is folded"
    );
}

/// #102: a restored library paints before it is scanned. `configure_sources`
/// seeds the Sources list (count 0) with no scan, so the first frame has
/// something to render and an empty library; the deferred off-thread scan then
/// folds the real tracks + counts in. Guards against the startup scan creeping
/// back onto the first-paint path.
#[test]
fn restored_sources_paint_before_the_deferred_scan() {
    let host = PlayerHandle::offline();
    host.configure_sources(&[(testdata_dir(), true)]);
    let s = State::new(host);
    // First paint: the source is listed (count 0, loading) but nothing scanned.
    assert_eq!(s.sources.len(), 1);
    assert_eq!(s.sources[0].path, testdata_dir());
    assert_eq!(s.sources[0].track_count, 0, "count 0 before the scan");
    assert!(
        s.library.is_empty(),
        "no blocking scan: the library is empty until the deferred scan runs"
    );
    // The deferred scan (synchronous here) folds the real library + counts in.
    let mut s = s;
    let up = s.host.rescan_sources().expect("deferred rescan");
    apply_watch(&mut s, up);
    assert!(
        !s.library.is_empty(),
        "the deferred scan populates the library"
    );
    assert!(
        s.sources[0].track_count > 0,
        "real counts replace the loading 0"
    );
}

/// A `State` routed to Settings seeded with a given source set. Each source's
/// availability is now derived by the host (a path that isn't a readable dir
/// reads as offline), so the second argument is retained only for call-site
/// compatibility and no longer drives the offline state.
fn settings_state(folders: &[PathBuf], _unavailable: &[PathBuf]) -> State {
    let host = PlayerHandle::offline();
    if !folders.is_empty() {
        let _ = host.set_folders(folders);
    }
    let mut s = State::new(host);
    pin_persisted_layout(&mut s);
    s.route = Route::Settings;
    s
}

/// Reset the layout settings `State::new` loads from the SHARED test config dir,
/// UI zoom and sidebar geometry, to their defaults. Another test persisting e.g.
/// a Ctrl+= zoom concurrently would otherwise leak into a layout assertion (seen
/// in CI: the every-locale sweep rendered Genres at ~1.1× zoom and overflowed the
/// 900 px window). Tests that exercise those settings set them explicitly anyway.
fn pin_persisted_layout(s: &mut State) {
    s.ui_zoom = 1.0;
    s.sidebar_width = views::sidebar::DEFAULT_WIDTH;
    s.sidebar_collapsed = false;
}

/// Click the element with `key`: find its position, drive a full
/// move/down/up pointer gesture there, then re-render. The harness-level
/// analogue of a real click, for e2e navigation tests.
fn click_key(rt: &mut Runtime<State>, key: &str) {
    let (x, y) = rt
        .find(key)
        .unwrap_or_else(|| panic!("no element with key {key:?} to click"));
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
}

/// Walk every laid-out node and return human-readable offenders: a visible
/// node whose box leaves the window horizontally, or a text node an ancestor
/// clips horizontally. Both are the signature of a label or action row a
/// longer locale overflowed because it didn't wrap or shrink. We judge the
/// horizontal axis only, vertical overflow is legitimate (the settings pane
/// and the queue scroll), so comparing `rect` against `visible`/the window on
/// x alone keeps scrolled content from reading as a failure.
fn horizontal_overflows(rt: &Runtime<State>, viewport_w: f32) -> Vec<String> {
    const TOL: f32 = 1.0;
    let els = rt.elements();
    // A horizontal scroll viewport (Home's genre + crate filmstrips, `El::scroll_x`)
    // lays its content out at its natural width, WIDER than the window, then clips and
    // scrolls it. That content is no more "running off the window" than a vertical
    // list's rows below the fold are, so exclude each horizontal scroller and its
    // subtree, exactly as this check already tolerates vertical scroll by judging the
    // X axis alone. A scroller's descendants carry its key in their `/`-joined `path`.
    let hscroll_keys: Vec<String> = els
        .iter()
        .filter(|e| e.scroll_axes[0])
        .filter_map(|e| e.key.clone())
        .collect();
    let mut bad = Vec::new();
    for e in &els {
        // A node mid-exit or faded out is allowed off-stage.
        if e.exiting || e.opacity <= 0.01 {
            continue;
        }
        // Itself a horizontal scroller, or inside one: its horizontal extent is managed
        // by the filmstrip (clip + scroll), not an overflow bug.
        if e.scroll_axes[0] || hscroll_keys.iter().any(|k| e.path.contains(k.as_str())) {
            continue;
        }
        let [x, _y, w, _h] = e.rect;
        let id = e.key.clone().unwrap_or_else(|| e.path.clone());
        let shows = e.text.as_deref().unwrap_or("");
        // (a) the drawn box must stay inside the window horizontally.
        if x < -TOL || x + w > viewport_w + TOL {
            bad.push(format!(
                "off-window [{id}] text={shows:?} x={x:.0} w={w:.0} (window {viewport_w:.0})"
            ));
            continue;
        }
        // (b) text must not be horizontally clipped by an ancestor: `visible`
        // (what ancestors' clips leave) must still span the drawn width.
        if !shows.is_empty() {
            let [vx, _vy, vw, _vh] = e.visible;
            if vx > x + TOL || vw + TOL < w {
                bad.push(format!(
                    "clipped text [{id}] {shows:?} rect_w={w:.0} visible_w={vw:.0}"
                ));
            }
        }
    }
    bad
}

/// Settings must survive every shipped locale without a label or action row
/// overflowing the window or being clipped, German and Spanish run far
/// longer than the English the layout was first sized against. Renders each
/// category in each locale through the real `view` and asserts the layout
/// contains itself. This is the regression net for i18n text robustness.
#[test]
fn settings_layout_contains_itself_in_every_locale() {
    // Hold the locale lock across the whole sweep: this test flips the
    // global locale per iteration, so it must not interleave with a test
    // asserting a specific localised string (see `use_test_locale`).
    let _locale = config::use_test_locale("en");
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let tabs = [
        ("Appearance", SettingsTab::Appearance),
        ("MusicData", SettingsTab::MusicData),
        ("Audio", SettingsTab::Audio),
        ("Keyboard", SettingsTab::Keyboard),
        ("About", SettingsTab::About),
    ];
    // A roomy window and a cramped one: the narrow pass is where button rows
    // (theme / language / ReplayGain) must wrap rather than overflow.
    let viewports = [(1100.0_f32, 720.0_f32), (900.0, 640.0)];
    // One watched folder so the Music Data source row (name + remove ✕) is
    // exercised too, not just the empty state.
    let folder = testdata_dir().join("a-reasonably-long-source-folder-name");
    let mut failures = Vec::new();
    for &viewport in &viewports {
        for &loc in LOCALES {
            for (tab_name, tab) in tabs {
                let mut s = settings_state(std::slice::from_ref(&folder), &[]);
                s.settings_tab = tab;
                apply_locale(loc);
                let mut rt = Runtime::new(s, view, viewport, env);
                rt.frame(0.0);
                for bad in horizontal_overflows(&rt, viewport.0) {
                    failures.push(format!("[{loc}/{tab_name}@{}] {bad}", viewport.0));
                }
            }
        }
    }
    apply_locale("en"); // don't leak the locale into sibling tests
    assert!(
        failures.is_empty(),
        "{} settings layout overflow(s) across locales:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// A library scanned from the committed testdata, so Library / Albums / the
/// queue render real rows (not just empty states) for the layout sweep.
fn populated_state() -> State {
    let mut s = State::new(PlayerHandle::offline());
    pin_persisted_layout(&mut s);
    if let Ok(up) = s.host.add_folder(&testdata_dir()) {
        apply_watch(&mut s, up);
    }
    s
}

/// Unit 0's EQ (test convenience, every EQ test keeps unit 0 an EQ, and the
/// first card is the one these tests drive). Replaces the old
/// `eq_bands`/`eq_preamp`/`eq_enabled` mirror reads.
fn active_eq(s: &State) -> &EqUnit {
    s.dsp_units[0].as_eq().unwrap()
}

/// Unit 0's EQ, mutable (for tests that seed bands/preamp/enable).
fn active_eq_mut(s: &mut State) -> &mut EqUnit {
    s.dsp_units[0].as_eq_mut().unwrap()
}

/// Clicking the now-playing heart opens the add-to-playlist dialogue for the
/// current track (sets `add_to_playlist_for`). Driven through the full app
/// `view`; the panel-only harness in `views::player` does not route pointer
/// events to the panel's buttons, so the click-through lives here.
#[test]
fn now_playing_heart_opens_the_add_to_playlist_dialogue() {
    let _g = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    let id = s
        .library
        .first()
        .map(|t| t.id)
        .expect("the test library has tracks");
    s.now_playing_id = Some(id);
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    rt.frame(0.0);
    click_key(&mut rt, "np-heart");
    assert_eq!(rt.state.add_to_playlist_for, vec![id]);
}

/// The window-close decision: hide to the tray ONLY when the preference is on, this is
/// an ordinary close, AND a tray is present to restore from. A genuine app-quit always
/// quits; with the preference off (or no tray) a close quits as before the feature.
#[test]
fn close_action_hides_only_when_enabled_present_and_not_quitting() {
    use CloseAction::{Hide, Quit};
    // (minimize_to_tray, quitting, tray_present)
    assert_eq!(
        close_action(true, false, true),
        Hide,
        "pref on, plain close, tray present -> hide"
    );
    assert_eq!(
        close_action(false, false, true),
        Quit,
        "pref off, plain close -> quit (old behaviour)"
    );
    assert_eq!(
        close_action(false, true, true),
        Quit,
        "pref off, app quit -> quit"
    );
    assert_eq!(
        close_action(true, true, true),
        Quit,
        "pref on, genuine app quit -> quit anyway"
    );
    assert_eq!(
        close_action(true, false, false),
        Quit,
        "pref on but NO tray -> quit, never strand the app hidden"
    );
}

#[test]
fn set_minimize_to_tray_round_trips_state_and_persists() {
    let _g = config::use_test_config_dir();
    let mut s = State::new(PlayerHandle::recording());
    assert!(!s.minimize_to_tray, "off by default");
    set_minimize_to_tray(&mut s, true);
    assert!(
        s.minimize_to_tray && config::load_minimize_to_tray(),
        "set + persisted"
    );
    set_minimize_to_tray(&mut s, false);
    assert!(!s.minimize_to_tray && !config::load_minimize_to_tray());
}

#[test]
fn the_tray_hint_is_armed_until_shown_then_never_again() {
    let _g = config::use_test_config_dir();
    let mut s = State::new(PlayerHandle::recording());
    assert!(!s.tray_hint_pending && !s.tray_hint_seen);
    // Hiding arms the hint but does NOT persist "seen" yet: a user who never reopens
    // (quits from the tray) must still get the hint on a later session.
    note_first_hide_to_tray(&mut s);
    assert!(s.tray_hint_pending, "the first hide arms the one-time hint");
    assert!(
        !s.tray_hint_seen && !config::load_tray_hint_seen(),
        "not marked seen until the banner is actually shown"
    );
    // Dismissing the shown banner records it persistently; a later hide never re-arms.
    dismiss_tray_hint(&mut s);
    assert!(
        !s.tray_hint_pending && s.tray_hint_seen && config::load_tray_hint_seen(),
        "dismissing clears + persists seen"
    );
    note_first_hide_to_tray(&mut s);
    assert!(!s.tray_hint_pending, "the hint shows at most once, ever");
}

/// The minimized-to-tray TOAST renders through the real `view` when pending, and its ✕
/// clears it + persists "seen", end to end (so reopening after a hide reassures once).
#[test]
fn the_tray_toast_renders_and_dismisses() {
    let _g = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.tray_hint_pending = true;
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    rt.frame(0.0);
    assert!(
        rt.find("toast-tray").is_some(),
        "the minimized-to-tray toast shows while pending"
    );
    click_key(&mut rt, "toast-tray-dismiss");
    rt.frame(0.0);
    assert!(!rt.state.tray_hint_pending, "the ✕ clears the pending hint");
    assert!(rt.find("toast-tray").is_none(), "and the toast is gone");
    assert!(
        rt.state.tray_hint_seen && config::load_tray_hint_seen(),
        "dismissing records the hint as seen, so it never shows again"
    );
}

/// The "Turn off" action on the tray toast disables the preference AND dismisses it,
/// through the real `view`.
#[test]
fn the_tray_toast_turn_off_disables_the_preference() {
    let _g = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    set_minimize_to_tray(&mut s, true);
    s.tray_hint_pending = true;
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    rt.frame(0.0);
    click_key(&mut rt, "toast-tray-off");
    rt.frame(0.0);
    assert!(
        !rt.state.minimize_to_tray && !config::load_minimize_to_tray(),
        "Turn off disables + persists the preference"
    );
    assert!(
        !rt.state.tray_hint_pending && rt.find("toast-tray").is_none(),
        "and dismisses the toast"
    );
}

/// A source that cannot be loaded renders a bottom-right toast through the real `view`, and
/// its ✕ silences that source so the toast disappears (end to end, the universal toast
/// surface, not a Sources-page-only notice).
#[test]
fn an_unavailable_source_toast_renders_and_dismisses() {
    let _g = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    let root = PathBuf::from("/media/usb/Music");
    s.sources = vec![soul_player_host::SourceStatus {
        path: root.clone(),
        enabled: true,
        available: false,
        track_count: 0,
        kind: SourceKind::Local { path: root.clone() },
        remote: None,
        index_skew: None,
    }];
    let card = format!("toast-source-unavailable-{}", root.to_string_lossy());
    let dismiss_btn = format!(
        "toast-source-unavailable-dismiss-{}",
        root.to_string_lossy()
    );
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    rt.frame(0.0);
    assert!(
        rt.find(&card).is_some(),
        "an unavailable source shows a toast"
    );
    click_key(&mut rt, &dismiss_btn);
    rt.frame(0.0);
    assert!(
        rt.state
            .source_toast_dismissed
            .contains(&root.to_string_lossy().into_owned()),
        "the ✕ silences this source"
    );
    assert!(rt.find(&card).is_none(), "and the toast is gone");
}

/// The Behavior settings toggle flips + persists the minimize-to-tray preference,
/// driven end to end through the real Settings view.
#[test]
fn the_behavior_toggle_flips_minimize_to_tray() {
    let _g = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Appearance;
    assert!(!s.minimize_to_tray, "off by default");
    let mut rt = Runtime::new(s, view, (1100.0, 900.0), env);
    rt.frame(0.0);
    rt.frame(0.0);
    click_key(&mut rt, "minimize-to-tray-toggle");
    rt.frame(0.0);
    assert!(rt.state.minimize_to_tray, "clicking the toggle turns it on");
    assert!(config::load_minimize_to_tray(), "and persists");
}

/// Full heart -> dialogue -> toggle membership flow, driven end-to-end
/// through the real app `view` (not the overlay-only harness in
/// `views::add_to_playlist`, which already covers the toggle in
/// isolation): clicking the now-playing heart opens the dialogue for the
/// current track, pressing a playlist's pick row adds the track and
/// persists it, and pressing the SAME row again removes it, all without
/// the dialogue closing in between.
#[test]
fn e2e_heart_opens_dialogue_and_toggles_membership() {
    let _g = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    let id = s
        .library
        .first()
        .map(|t| t.id)
        .expect("the test library has tracks");
    s.now_playing_id = Some(id);
    let pid = s.playlists.create("Mix");
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    rt.frame(0.0);

    click_key(&mut rt, "np-heart");
    rt.settle_all();
    rt.frame(0.0);
    assert_eq!(
        rt.state.add_to_playlist_for,
        vec![id],
        "the heart opens the add-to-playlist dialogue for the playing track"
    );

    let pick_key = format!("add-to-playlist-pick-{pid}");
    click_key(&mut rt, &pick_key);
    assert_eq!(
        playlists::PlaylistStore::load()
            .get(pid)
            .unwrap()
            .entries
            .len(),
        1,
        "the first press on the row adds the track to the playlist"
    );
    assert_eq!(
        rt.state.add_to_playlist_for,
        vec![id],
        "the dialogue stays open across the add"
    );

    click_key(&mut rt, &pick_key);
    assert_eq!(
        playlists::PlaylistStore::load()
            .get(pid)
            .unwrap()
            .entries
            .len(),
        0,
        "a second press on the same row removes the track again"
    );
    assert_eq!(
        rt.state.add_to_playlist_for,
        vec![id],
        "the dialogue stays open across the remove"
    );
}

/// End-to-end feed pipeline: as the player's now-playing state changes, the
/// media session receives the right `Update`s over its channel, track
/// metadata (resolved from the library) on a track change, playback on a
/// play/pause flip, and `stopped` when nothing is playing.
#[test]
fn media_session_feed_publishes_track_then_playback_on_change() {
    let mut s = populated_state();
    let id = s
        .library
        .first()
        .map(|t| t.id)
        .expect("the test library has tracks");
    let expected = s.track(id).cloned().expect("the track resolves");
    let (tx, rx) = std::sync::mpsc::channel();
    s.media_tx = Some(tx);

    // A track starts playing → a Track update then a Playback update.
    // `play_state` is set alongside `playing` throughout: the media session
    // reads the three-way state to tell Paused from Stopped, so a fixture
    // that only flips the bool would describe a state the backend never
    // produces (playing, yet stopped).
    s.now_playing_id = Some(id);
    s.playing = true;
    s.play_state = PlayState::Playing;
    s.position_secs = 12.0;
    s.duration_secs = 200.0;
    feed_media_session(&mut s);

    match rx.try_recv().expect("a track-metadata update") {
        media_session::Update::Track(meta) => {
            assert_eq!(meta.title, expected.title.clone().unwrap_or_default());
            assert_eq!(meta.duration_secs, expected.duration_secs);
        }
        media_session::Update::Playback(_) => panic!("expected a Track update first"),
    }
    match rx.try_recv().expect("a playback update") {
        media_session::Update::Playback(pb) => {
            assert!(pb.playing && !pb.stopped);
            assert_eq!(pb.position_secs, 12.0);
        }
        media_session::Update::Track(_) => panic!("expected a Playback update"),
    }

    // Pausing the same track pushes only a playback update.
    s.playing = false;
    s.play_state = PlayState::Paused;
    feed_media_session(&mut s);
    match rx.try_recv().expect("a playback update on pause") {
        media_session::Update::Playback(pb) => assert!(!pb.playing && !pb.stopped),
        media_session::Update::Track(_) => panic!("expected Playback on pause"),
    }

    // Stopping a track that is STILL LOADED reports stopped, not paused,
    // MPRIS has a distinct `Stopped` status, and the loaded track means
    // `now_playing_id` is no help in telling the two apart.
    s.play_state = PlayState::Stopped;
    feed_media_session(&mut s);
    match rx.try_recv().expect("a playback update on stop") {
        media_session::Update::Playback(pb) => assert!(pb.stopped, "stop must report stopped"),
        media_session::Update::Track(_) => panic!("expected Playback on stop"),
    }

    // Unloading the track keeps reporting stopped.
    s.now_playing_id = None;
    feed_media_session(&mut s);
    match rx.try_recv().expect("a playback update on unload") {
        media_session::Update::Playback(pb) => assert!(pb.stopped),
        media_session::Update::Track(_) => panic!("expected Playback on unload"),
    }
    assert!(rx.try_recv().is_err(), "no extra updates queued");
}

/// The same contain-itself invariant as settings, but swept across the whole
/// app, Library, Albums and a populated queue/now-playing panel, in every
/// locale at two widths. This is the general i18n-overflow net; new views get
/// coverage by adding a scene here.
#[test]
fn app_layout_contains_itself_in_every_locale() {
    // Hold the locale lock across the whole sweep (see `use_test_locale`):
    // this test cycles every locale and must not race a localised-string
    // assertion in a sibling test.
    let _locale = config::use_test_locale("en");
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let viewports = [(1100.0_f32, 720.0_f32), (900.0, 640.0)];
    // Name → state tweak, the same `fn(&mut State)` shape as a `--scene`.
    type NamedScene = (&'static str, fn(&mut State));
    let scenes: [NamedScene; 5] = [
        ("library", |s: &mut State| s.route = Route::Library),
        ("albums", |s: &mut State| s.route = Route::Albums),
        ("genres", |s: &mut State| s.route = Route::Genres),
        // Populates now-playing + both queue bands from the library; the
        // sidebar panel then renders over whatever route is active.
        ("queue", scene_queue),
        ("settings-music", |s: &mut State| {
            s.route = Route::Settings;
            s.settings_tab = SettingsTab::MusicData;
        }),
    ];
    let mut failures = Vec::new();
    for &viewport in &viewports {
        for &loc in LOCALES {
            for (scene_name, scene) in scenes {
                let mut s = populated_state();
                scene(&mut s);
                apply_locale(loc);
                let mut rt = Runtime::new(s, view, viewport, env);
                rt.frame(0.0);
                for bad in horizontal_overflows(&rt, viewport.0) {
                    failures.push(format!("[{loc}/{scene_name}@{}] {bad}", viewport.0));
                }
            }
        }
    }
    apply_locale("en");
    assert!(
        failures.is_empty(),
        "{} app layout overflow(s) across locales:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// The Fix Tags modal must not overflow horizontally in ANY locale, at a wide
/// desktop width and a narrow (mobile) one. German (the longest-label locale)
/// clipped the "Clear" bulk button off the modal's right edge at narrow widths
/// until the toolbar buttons were flattened to wrap individually; the desktop
/// The "fill empty only" apply policy drops, from each edit, any field the
/// track already has a non-blank value for, so a bulk set never overwrites an
/// existing tag; a field the track lacks is kept, and an edit left with no
/// fields is removed.
#[test]
fn fill_only_keeps_edits_only_for_empty_fields() {
    use soul_player_host::{MetaField, TrackEdit, TrackView};
    let lib = vec![TrackView {
        audio_key: 5,
        title: Some("Existing Title".into()),
        album: None,
        ..Default::default()
    }];
    let edits = vec![TrackEdit {
        audio_key: 5,
        path: std::path::PathBuf::new(),
        fields: vec![
            (MetaField::Title, Some("New Title".into())),
            (MetaField::Album, Some("New Album".into())),
        ],
    }];
    let filtered = crate::filter_fill_only(edits, &lib);
    assert_eq!(filtered.len(), 1);
    assert_eq!(
        filtered[0].fields.len(),
        1,
        "only the empty-field edit survives"
    );
    assert_eq!(filtered[0].fields[0].0, MetaField::Album);

    // An edit whose every field is already filled drops out entirely.
    let all_filled = vec![TrackEdit {
        audio_key: 5,
        path: std::path::PathBuf::new(),
        fields: vec![(MetaField::Title, Some("x".into()))],
    }];
    assert!(crate::filter_fill_only(all_filled, &lib).is_empty());
}

/// `app_layout_contains_itself_in_every_locale` sweep never caught it because
/// the buttons fit at 900px+. Guards that regression across every locale.
#[test]
fn metadata_modal_fits_in_every_locale() {
    let _locale = config::use_test_locale("en");
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let viewports = [(1100.0_f32, 760.0_f32), (440.0, 820.0)];
    type NamedScene = (&'static str, fn(&mut State));
    let scenes: [NamedScene; 2] = [("review", scene_metadata), ("all", scene_metadata_all)];
    let mut failures = Vec::new();
    for &viewport in &viewports {
        for &loc in LOCALES {
            for (name, scene) in scenes {
                let mut s = populated_state();
                scene(&mut s);
                // In All-tracks, also exercise a cell mid-edit (the inline text
                // input) so its box is measured for overflow, not just the labels.
                if name == "all"
                    && let Some(key) = s.library.first().map(|t| t.audio_key)
                {
                    crate::views::metadata::begin_meta_edit(
                        &mut s,
                        key,
                        crate::metadata_manager::UiField::Album,
                        "Editing",
                    );
                    // A ticked track raises the bulk bar, so it is measured too.
                    s.metadata_mgr.toggle_selected(key);
                }
                apply_locale(loc);
                let mut rt = Runtime::new(s, view, viewport, env);
                rt.frame(0.0);
                for bad in horizontal_overflows(&rt, viewport.0) {
                    failures.push(format!("[{name}/{loc}@{}] {bad}", viewport.0));
                }
            }
        }
    }
    apply_locale("en");
    assert!(
        failures.is_empty(),
        "{} Fix Tags overflow(s) across locales:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// The modal card must fit SHORT / NARROW windows: the measured-chrome body
/// sizing shrinks the body so the fixed header + footer are never clipped off
/// the top or bottom. A regression guard for the body-cap vertical overflow.
#[test]
fn metadata_modal_card_fits_short_windows() {
    let _locale = config::use_test_locale("en");
    let env = Env {
        system_dark: true,
        scale: 1.0,
    };
    // Realistic short / narrow windows (a desktop window this short is already
    // cramped; below this the fixed chrome alone fills the window).
    let viewports = [
        (1100.0_f32, 440.0_f32),
        (380.0, 580.0),
        (900.0, 500.0),
        (700.0, 520.0),
    ];
    let mut failures = Vec::new();
    for &(w, h) in &viewports {
        let mut s = populated_state();
        scene_metadata_all(&mut s);
        let mut rt = Runtime::new(s, view, (w, h), env);
        // Two frames so the measured-chrome body sizing (which reads the prior
        // frame's layout) converges before we measure the card.
        rt.frame(0.0);
        rt.frame(0.0);
        let card = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("metadata-modal-card"));
        let Some(card) = card else {
            failures.push(format!("{w}x{h}: no modal card rendered"));
            continue;
        };
        let [_, y, _, ch] = card.rect;
        if y < -1.0 {
            failures.push(format!("{w}x{h}: card top clipped (y={y:.0})"));
        }
        if y + ch > h + 1.0 {
            failures.push(format!(
                "{w}x{h}: card overflows window bottom (y+h={:.0} > {h:.0})",
                y + ch
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "modal card does not fit short windows:\n{}",
        failures.join("\n")
    );
}

/// The Task 11 completeness-plus-overflow safety net for the Playlists
/// feature: the same contain-itself invariant
/// `app_layout_contains_itself_in_every_locale` checks, but for the two
/// routes that test's scene list doesn't cover: the Playlists list and a
/// playlist's detail page. A fresh on-disk playlist is seeded through the
/// real `PlaylistStore` (two of the testdata library's own tracks, so the
/// hero's "{n} tracks · {duration}" string and a resolved track row both
/// render, not just the empty state) under the test thread's config dir.
#[test]
fn playlists_layout_contains_itself_in_every_locale() {
    // This test cycles the process-GLOBAL i18n locale over every locale, so it must
    // hold the locale lock (acquired FIRST, before the config lock, per the documented
    // ordering in config.rs) or it races sibling tests asserting exact English strings,
    // the known i18n flake. Its sibling sweepers (app_layout_/settings_layout_) do
    // the same.
    let _locale = config::use_test_locale("en");
    let _guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let viewports = [(1100.0_f32, 720.0_f32), (900.0, 640.0)];
    let mut failures = Vec::new();
    for &viewport in &viewports {
        for &loc in LOCALES {
            // A clean store per pass: exactly one playlist, so the list
            // page's row count (and thus its layout) doesn't grow across
            // iterations of this loop.
            let _ = std::fs::remove_dir_all(playlists::playlist_store_path());

            let mut list_state = populated_state();
            let seed_tracks: Vec<(u32, String, String, String, f64)> = list_state
                .library
                .iter()
                .take(2)
                .map(|t| {
                    (
                        t.id,
                        t.title.clone().unwrap_or_default(),
                        t.artist.as_deref().unwrap_or_default().to_string(),
                        t.album.as_deref().unwrap_or_default().to_string(),
                        t.duration_secs,
                    )
                })
                .collect();
            assert_eq!(
                seed_tracks.len(),
                2,
                "the testdata library has at least two tracks to seed a playlist from"
            );
            let id = list_state.playlists.create("Road Trip");
            for (tid, title, artist, album, duration_secs) in seed_tracks {
                if let Some(locator) = list_state.host.locator_of(tid) {
                    list_state.playlists.add_entry(
                        id,
                        playlists::PlaylistEntry {
                            locator,
                            snapshot: soul_player_host::TrackSnapshot {
                                title,
                                artist,
                                album,
                                duration_secs: duration_secs.round() as u32,
                                track_no: None,
                                disc_no: None,
                            },
                            mbid: None,
                            track_ref: None,
                            audio_key: None,
                        },
                    );
                }
            }
            list_state.route = Route::Playlists;
            apply_locale(loc);
            let mut rt = Runtime::new(list_state, view, viewport, env);
            rt.frame(0.0);
            for bad in horizontal_overflows(&rt, viewport.0) {
                failures.push(format!("[{loc}/playlists@{}] {bad}", viewport.0));
            }

            // The same seeded playlist's detail page, re-loaded from disk
            // (what the list pass above just persisted) the way a real
            // navigation would.
            let mut detail_state = populated_state();
            detail_state.route = Route::Playlist;
            detail_state.open_playlist = Some(id);
            apply_locale(loc);
            let mut rt = Runtime::new(detail_state, view, viewport, env);
            rt.frame(0.0);
            for bad in horizontal_overflows(&rt, viewport.0) {
                failures.push(format!("[{loc}/playlist-detail@{}] {bad}", viewport.0));
            }
        }
    }
    apply_locale("en");
    assert!(
        failures.is_empty(),
        "{} playlists layout overflow(s) across locales:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// Whether any rendered element's text contains `needle`. Mirrors
/// `views::playlists`' and `views::playlist_detail`'s own `shows`, redone
/// here since those are private to their own test modules.
fn shows(rt: &Runtime<State>, needle: &str) -> bool {
    rt.elements()
        .into_iter()
        .any(|e| e.text.as_deref().is_some_and(|t| t.contains(needle)))
}

/// Capstone end-to-end: the full user flow through the real `Runtime`, from
/// an empty Playlists page to a playing playlist, over a real scanned
/// `testdata/` library. Exercises every handoff Tasks 1-11 built in one
/// pass: the real inline New-playlist field (click to focus, IME commit,
/// Enter) persists "Mix" to the on-disk `PlaylistStore`; the shared
/// `add_track_to_playlist` helper (the same call the Add-to-playlist
/// overlay's pick list and its own New-playlist field both make) appends
/// the library's first two tracks, in order; navigating into the playlist
/// renders its name; and Play All issues a `PlayContext` carrying exactly
/// those two resolved ids, in that order.
#[test]
fn e2e_new_playlist_add_tracks_then_play_all() {
    let _g = config::use_test_config_dir();
    let _ = std::fs::remove_dir_all(playlists::playlist_store_path());

    let host = PlayerHandle::recording();
    host.open_folder(&testdata_dir()).expect("scan testdata");
    let mut s = State::new(host);
    s.route = Route::Playlists;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);

    // Create "Mix" through the real inline New-playlist field: reveal it via
    // the top bar's "New playlist" button, click to focus, type via IME
    // commit, confirm with Enter (the same mechanics `views::playlists`' own
    // `trigger_new_playlist` test helper drives).
    click_key(&mut rt, "playlists-new");
    rt.frame(0.0);
    // The field drops in animated; settle so it is hittable/focusable.
    rt.settle_all();
    rt.frame(0.0);
    let (x, y) = rt
        .find("playlist-new-input")
        .expect("the new-playlist field renders");
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    rt.ime(rune::Ime::Commit("Mix".to_string()));
    rt.frame(0.0);
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(0.0);

    let pid = playlists::PlaylistStore::load().list()[0].id;

    // Add the library's first two tracks, in order, via the shared helper
    // production code's own "add to playlist" surfaces call
    // (`views::add_to_playlist::add_track_to_playlist`), bypassing the
    // overlay's click plumbing exactly as that module's own tests do.
    let ids: Vec<u32> = rt.state.library.iter().take(2).map(|t| t.id).collect();
    assert_eq!(
        ids.len(),
        2,
        "the scanned testdata library has at least two tracks"
    );
    for &tid in &ids {
        rt.update(move |st: &mut State, _tx: &mut Tx| {
            crate::views::add_to_playlist::add_track_to_playlist(st, tid, pid);
        });
    }
    rt.frame(0.0);

    // Navigate into the playlist: its name renders.
    rt.update(move |st: &mut State, _tx: &mut Tx| {
        navigate_to(st, Route::Playlist, None, None, None, Some(pid));
    });
    rt.frame(0.0);
    assert!(
        shows(&rt, "Mix"),
        "the playlist's name renders on its detail page"
    );

    // The freshly-navigated detail page's hero (and its Play All pill)
    // enter-animates in (opacity/position mid-flight on the first frame);
    // settle instantly so it's actually pickable, the same `settle_all`
    // pattern used elsewhere in this app (e.g. `playlist_detail.rs`'s own
    // delete-confirm test).
    rt.settle_all();
    rt.frame(0.0);

    // Play All issues PlayContext with both resolved ids, in entry order.
    click(&mut rt, "playlist-play-all");
    let cmd = rt
        .state
        .host
        .recorded_commands()
        .last()
        .cloned()
        .expect("Play All sent a command");
    match cmd {
        Command::PlayContext {
            ids: played,
            start: 0,
        } => assert_eq!(
            played, ids,
            "Play All plays exactly the two added tracks, in entry order"
        ),
        other => panic!("expected PlayContext starting at 0, got {other:?}"),
    }
}

/// Capstone end-to-end for the custom-cover feature, driven through the real
/// `Runtime`: create a playlist over two of the testdata library's tracks and
/// open it, open the hover pencil's manage dialogue, pick a real PNG and confirm
/// the crop step (the shared album `playlist-edit-artwork` -> `artwork-edit-change`
/// -> `artwork-crop-confirm` -> `PlaylistStore::set_custom_cover` flow), then
/// assert the detail hero renders the custom image (`playlist-hero-image`) AND,
/// back on the Playlists list, the row's own thumbnail does too
/// (`playlist-cover-{id}-custom`, `views::playlists::playlist_cover_el`'s `Custom`
/// branch) AND the cover file persisted on disk. Then remove it through the manage
/// dialogue's delete action and assert everything reverts: the hero image is gone,
/// `custom_cover_path` is `None` again, and the file itself is deleted.
#[test]
fn e2e_set_then_remove_a_custom_playlist_cover() {
    let _g = config::use_test_config_dir();
    let _ = std::fs::remove_dir_all(playlists::playlist_store_path());

    let mut s = populated_state();
    let seed_ids: Vec<u32> = s.library.iter().take(2).map(|t| t.id).collect();
    assert_eq!(
        seed_ids.len(),
        2,
        "the testdata library has at least two tracks to seed a playlist from"
    );
    let pid = s.playlists.create("Mix");
    for &tid in &seed_ids {
        let track = s.library.iter().find(|t| t.id == tid).unwrap().clone();
        let locator = s
            .host
            .locator_of(tid)
            .expect("a scanned track resolves a durable locator");
        s.playlists.add_entry(
            pid,
            playlists::PlaylistEntry {
                locator,
                snapshot: soul_player_host::TrackSnapshot {
                    title: track.title.clone().unwrap_or_default(),
                    artist: track.artist.as_deref().unwrap_or_default().to_string(),
                    album: track.album.as_deref().unwrap_or_default().to_string(),
                    duration_secs: track.duration_secs.round() as u32,
                    track_no: None,
                    disc_no: None,
                },
                mbid: None,
                track_ref: None,
                audio_key: None,
            },
        );
    }
    s.route = Route::Playlist;
    s.open_playlist = Some(pid);
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    rt.frame(0.0);
    assert!(
        rt.find("playlist-hero-image").is_none(),
        "no custom cover yet, so the hero falls back to its default"
    );

    // Set cover: open the manage dialogue through the hover pencil, pick a
    // real PNG, then confirm the crop step. Playlists now share the album's
    // pencil -> manage -> Change -> crop -> confirm flow.
    click_key(&mut rt, "playlist-edit-artwork");
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    click_key(&mut rt, "artwork-edit-change");
    rt.frame(0.0);
    let (kind, _opts) = rt.file_dialog().expect("Change opens an image file dialog");
    assert_eq!(kind, FileDialogKind::Open);
    rt.resolve_file_dialog(Some(write_temp_real_png())).unwrap();
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    click_key(&mut rt, "artwork-crop-confirm");
    rt.frame(0.0);

    assert!(
        rt.find("playlist-hero-image").is_some(),
        "the detail hero now renders the custom cover image"
    );
    let cover_path = playlists::PlaylistStore::load()
        .custom_cover_path(pid)
        .expect("the confirmed crop persisted as the playlist's custom cover");
    assert!(cover_path.exists(), "the stored cover file exists on disk");

    // Back to the Playlists list: the row's own thumbnail picks up the
    // same custom cover. The back button itself was part of the initial
    // mount (not freshly inserted), so it's clickable without settling;
    // the list page it lands on IS a fresh mid-session insert, so settle
    // before the next click.
    click_key(&mut rt, "detail-back");
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        rt.find(&format!("playlist-cover-{pid}-custom")).is_some(),
        "the Playlists list row's thumbnail also renders the custom cover"
    );

    // Back into the detail page (a fresh mid-session insert again): settle,
    // then remove the cover through the same manage dialogue.
    click_key(&mut rt, &format!("playlist-card-{pid}"));
    rt.settle_all();
    rt.frame(0.0);
    click_key(&mut rt, "playlist-edit-artwork");
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    click_key(&mut rt, "artwork-edit-delete");
    rt.frame(0.0);

    assert!(
        rt.find("playlist-hero-image").is_none(),
        "the hero reverts to its default once the cover is removed"
    );
    assert!(
        playlists::PlaylistStore::load()
            .custom_cover_path(pid)
            .is_none(),
        "the store no longer reports a custom cover"
    );
    assert!(!cover_path.exists(), "the cover file is deleted from disk");
}

/// Clicking an album's "Edit Artwork" button opens the image file dialog
/// and, on a pick, opens the CROP dialogue (the old Soul Audio Player's crop step)
/// rather than setting the cover directly: the pick seeds `State::artwork_crop`
/// and the crop modal renders, but NO cover is stored until the user confirms.
/// The full pick -> crop -> confirm -> stored-cover path is covered by
/// `e2e_edit_artwork_crop_then_set_album_cover` below.
#[test]
fn edit_artwork_pick_opens_the_crop_dialogue() {
    let _g = config::use_test_config_dir();
    let mut s = populated_state();
    let album_name = s
        .library
        .iter()
        .find_map(|t| t.album.as_deref().map(str::to_string))
        .filter(|a| !a.is_empty())
        .expect("the testdata library has at least one named album");
    let album_id = album_identity_named(&s, &album_name);
    s.route = Route::Album;
    s.open_album = Some(AlbumRef::by_name(&album_name));
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(
        rt.state
            .media
            .custom_path(&views::detail_page::entity_of_album(&album_id))
            .is_none(),
        "no custom cover yet"
    );

    // The pencil opens the MANAGE dialogue; Change opens the file dialog.
    click_key(&mut rt, "album-edit-artwork");
    rt.frame(0.0);
    assert!(
        rt.state.artwork_edit.is_some() && rt.find("artwork-edit-dialog").is_some(),
        "the pencil opens the manage dialogue"
    );
    rt.settle_all();
    rt.frame(0.0);
    click_key(&mut rt, "artwork-edit-change");
    rt.frame(0.0);
    let (kind, _opts) = rt.file_dialog().expect("Change opens an image file dialog");
    assert_eq!(kind, FileDialogKind::Open);
    rt.resolve_file_dialog(Some(write_temp_real_png())).unwrap();
    rt.frame(0.0);

    // The pick opens the crop step; it does NOT store a cover by itself.
    assert!(
        rt.state.artwork_crop.is_some(),
        "picking an image opens the crop dialogue"
    );
    assert!(
        rt.find("artwork-crop-dialog").is_some(),
        "the crop dialogue renders"
    );
    assert!(
        rt.state
            .media
            .custom_path(&views::detail_page::entity_of_album(&album_id))
            .is_none(),
        "picking alone stores no cover (the crop confirm does)"
    );
}

/// Build a recording-backed State over the scanned testdata library, so a test
/// can both render the album detail page and assert the playback commands a row
/// click issues. Mirrors `populated_state` (same `add_folder` + watch + pinned
/// layout) but with a command-recording handle.
fn recording_populated_state() -> State {
    let mut s = State::new(PlayerHandle::recording());
    pin_persisted_layout(&mut s);
    if let Ok(up) = s.host.add_folder(&testdata_dir()) {
        apply_watch(&mut s, up);
    }
    s
}

/// The first album in `s`'s grouping with at least `min` tracks (the testdata's
/// multi-format "Open Goldberg Variations" album qualifies).
fn multi_track_album(s: &State) -> crate::views::albums::Album {
    s.grouped_albums()
        .iter()
        .find(|a| a.ids.len() >= 2)
        .cloned()
        .expect("the testdata library has an album with at least two tracks")
}

/// End-to-end for "Hide from album": picking the menu item on an album track
/// greys it and drops it from the album's play context, while it stays on the
/// page and the next track takes over the lead play index (no off-by-one). The
/// hidden row is inert (a click issues no playback command), yet the menu flips
/// to "Show in album" which restores it.
#[test]
fn hiding_an_album_track_greys_it_drops_it_from_play_and_is_reversible() {
    let _g = config::use_test_config_dir();
    let mut s = recording_populated_state();
    let album = multi_track_album(&s);
    let open = album.open_ref();
    s.route = Route::Album;
    s.open_album = Some(open.clone());
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);

    // The album's play order before anything is hidden.
    let play: Vec<u32> = rt
        .state
        .album_page(&open)
        .expect("album page resolves")
        .play_ids
        .to_vec();
    assert!(
        play.len() >= 2,
        "need at least two tracks to test the shift"
    );
    let hide_id = play[0];

    // Open the first track's context menu exactly as its album row builds it (an
    // album-detail track, so `album_hidden = Some(false)`), then pick "Hide from
    // album": the real `run_item` -> `toggle_album_hidden` wiring.
    let open_for_menu = open.clone();
    rt.update(move |st: &mut State, _tx: &mut Tx| {
        views::track_menu::open_track_menu(
            st,
            views::track_menu::TrackMenu {
                anchor: views::track_menu::MenuAnchor::At(300.0, 300.0),
                target: views::track_menu::MenuTarget::Track {
                    id: hide_id,
                    ids: std::rc::Rc::from([hide_id]),
                    start: 0,
                    remote: false,
                    artist: None,
                    album: Some(open_for_menu),
                    album_hidden: Some(false),
                },
            },
        );
    });
    rt.frame(0.0);
    click_key(&mut rt, "track-menu-hide-from-album");

    // The track is now hidden from this album: still in `discs` (its row renders),
    // gone from `play_ids`, and `play_ids` is exactly the disc-order survivors.
    let page = rt.state.album_page(&open).expect("album page resolves");
    assert!(
        page.hidden.contains(&hide_id),
        "the track is recorded hidden"
    );
    assert!(
        !page.play_ids.contains(&hide_id),
        "the hidden track is dropped from the album play context"
    );
    let expected: Vec<u32> = play
        .iter()
        .copied()
        .filter(|id| !page.hidden.contains(id))
        .collect();
    assert_eq!(
        page.play_ids.to_vec(),
        expected,
        "play_ids is the disc order with exactly the hidden tracks removed"
    );
    assert!(
        rt.find(&format!("track-{hide_id}")).is_some(),
        "the hidden track keeps its (greyed) row on the album page"
    );

    // The greyed row is inert: clicking its body issues no playback command.
    let before = rt.state.host.recorded_commands().len();
    click_key(&mut rt, &format!("track-{hide_id}"));
    assert_eq!(
        rt.state.host.recorded_commands().len(),
        before,
        "clicking a hidden row does not start playback"
    );

    // Off-by-one: the first SURVIVING row maps to start index 0 of the filtered
    // play list (its `i` advanced past the hidden row above it), and clicking it
    // plays exactly that filtered context from 0.
    let survivor = page.play_ids[0];
    let survivor_ids = page.play_ids.to_vec();
    assert_ne!(survivor, hide_id);
    click_key(&mut rt, &format!("track-{survivor}"));
    match rt.state.host.recorded_commands().last().cloned() {
        Some(Command::PlayContext { ids, start }) => {
            assert_eq!(
                ids, survivor_ids,
                "the row plays the filtered album context"
            );
            assert_eq!(start, 0, "the first surviving row starts at index 0");
        }
        other => panic!("expected the surviving row to issue PlayContext, got {other:?}"),
    }

    // Un-hide it through the flipped menu item: it returns to the play context.
    let open_for_show = open.clone();
    rt.update(move |st: &mut State, _tx: &mut Tx| {
        views::track_menu::open_track_menu(
            st,
            views::track_menu::TrackMenu {
                anchor: views::track_menu::MenuAnchor::At(300.0, 300.0),
                target: views::track_menu::MenuTarget::Track {
                    id: hide_id,
                    ids: std::rc::Rc::from([hide_id]),
                    start: 0,
                    remote: false,
                    artist: None,
                    album: Some(open_for_show),
                    album_hidden: Some(true),
                },
            },
        );
    });
    rt.frame(0.0);
    click_key(&mut rt, "track-menu-show-in-album");
    let page = rt.state.album_page(&open).expect("album page resolves");
    assert!(
        !page.hidden.contains(&hide_id) && page.play_ids.contains(&hide_id),
        "showing the track again restores it to the play context"
    );
}

/// Hiding persists to disk and survives a reload: after the in-memory store is
/// dropped and re-read from `hidden.toml`, the same album still resolves that
/// track as hidden. Reloading only the store (keeping the one library, hence the
/// one stable source identity the durable keys are captured against) models a
/// restart whose persisted sources carry the same uids, the way playlist entries
/// resolve across a restart. The identity-match across a rescan's id renumbering
/// is covered at the store level by `hidden::tests`.
#[test]
fn a_hidden_album_track_stays_hidden_across_a_store_reload() {
    let _g = config::use_test_config_dir();
    let mut s = recording_populated_state();
    let album = multi_track_album(&s);
    let open = album.open_ref();
    s.open_album = Some(open.clone());
    let hide_id = s.album_page(&open).expect("album page resolves").play_ids[0];
    s.toggle_album_hidden(hide_id, true);
    assert!(
        !s.album_page(&open).unwrap().play_ids.contains(&hide_id),
        "hidden before the reload"
    );

    // Drop the in-memory store and re-read it from disk (a restart), then force
    // the album page to recompute against the reloaded store.
    s.hidden = hidden::HiddenStore::load();
    *s.album_page_cache.borrow_mut() = None;
    let page = s.album_page(&open).expect("album page resolves");
    assert!(
        page.hidden.contains(&hide_id),
        "the track is still hidden after reloading the store from disk"
    );
    assert!(
        !page.play_ids.contains(&hide_id),
        "and still dropped from the album play context after the reload"
    );
}

/// A REAL, decodable PNG (a tiny landscape gradient) written to a fresh temp
/// dir, unique per call. The crop pipeline actually decodes + crops this one
/// (unlike an 8-byte signature stub), so the crop e2e exercises the whole path.
fn write_temp_real_png() -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "soul_rune_crop_e2e_{}_{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("source.png");
    let mut img = image::RgbImage::new(64, 48);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = image::Rgb([(x * 4) as u8, (y * 5) as u8, 120]);
    }
    img.save(&path).unwrap();
    path
}

/// The album name of the testdata library's first named album, for the crop
/// e2e tests below.
fn first_album_name(s: &State) -> String {
    s.library
        .iter()
        .find_map(|t| t.album.as_deref().map(str::to_string))
        .filter(|a| !a.is_empty())
        .expect("the testdata library has at least one named album")
}

/// The identity of the album named `name` in `s`'s grouping (the cover key).
fn album_identity_named(s: &State, name: &str) -> covers::AlbumIdentity {
    s.grouped_albums()
        .iter()
        .find(|a| a.name == name)
        .map_or_else(|| panic!("no album named {name:?}"), |a| a.identity.clone())
}

/// Open an album detail page's "Edit Artwork", answer the file dialog with a
/// real PNG, and settle so the crop modal is mounted + hittable. Returns the
/// running `Runtime`. Shared by the two crop e2e tests.
fn open_artwork_crop(album_name: &str) -> Runtime<State> {
    let mut s = populated_state();
    s.route = Route::Album;
    s.open_album = Some(AlbumRef::by_name(album_name));
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    // Pencil -> the manage dialogue (a fresh modal: settle before its buttons)
    // -> Change -> the file dialog.
    click_key(&mut rt, "album-edit-artwork");
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    click_key(&mut rt, "artwork-edit-change");
    rt.frame(0.0);
    let (kind, _opts) = rt.file_dialog().expect("Change opens an image file dialog");
    assert_eq!(kind, FileDialogKind::Open);
    rt.resolve_file_dialog(Some(write_temp_real_png())).unwrap();
    rt.frame(0.0);
    // The crop modal is also a fresh insert, so settle before driving it.
    rt.settle_all();
    rt.frame(0.0);
    rt
}

/// The crop flow end-to-end: Edit Artwork → file dialog → the CROP dialogue
/// opens → the zoom slider is present → Set-as-cover crops + stores the result.
/// Picking no longer sets the cover directly; the crop step does, and it
/// stores a freshly-encoded PNG (never touching the source music files).
#[test]
fn e2e_edit_artwork_crop_then_set_album_cover() {
    let _g = config::use_test_config_dir();
    let album_name = first_album_name(&populated_state());

    let mut rt = open_artwork_crop(&album_name);
    let album_id = album_identity_named(&rt.state, &album_name);
    assert!(
        rt.find("artwork-crop-dialog").is_some(),
        "the crop dialogue appeared after the pick"
    );
    assert!(
        rt.state.artwork_crop.is_some(),
        "the crop state is set (picking opens the crop step, not a direct cover set)"
    );
    assert!(
        rt.state
            .media
            .custom_path(&views::detail_page::entity_of_album(&album_id))
            .is_none(),
        "no cover is stored until the crop is confirmed"
    );

    // Zoom is a slider now; it is present in the dialogue. (Its value->scale
    // mapping is covered by the `zoom01`/`set_zoom01` unit tests.)
    assert!(
        rt.find("artwork-crop-zoom").is_some(),
        "the crop dialogue has a zoom slider"
    );

    // Confirm: crop + store.
    click_key(&mut rt, "artwork-crop-confirm");
    let stored = rt
        .state
        .media
        .custom_path(&views::detail_page::entity_of_album(&album_id))
        .expect("Set as cover stored a cropped cover");
    assert!(
        rt.state.artwork_crop.is_none(),
        "confirming closes the dialogue"
    );
    assert_eq!(
        stored.extension().and_then(|e| e.to_str()),
        Some("png"),
        "the stored cover is a PNG (the re-encoded crop)"
    );
    assert!(stored.exists(), "the stored cover file exists on disk");
}

/// Regression for #720 ("the slider lets me go past the maximum"): in the content-sized Edit
/// Artwork crop dialogue, dragging the zoom slider to (and past) its right end must leave the
/// thumb and the filled bar WITHIN the visible track, not overshooting out toward the `+` cap.
/// The crop panel shrink-wraps to the crop frame, so the slider's reported box is wider than the
/// track it actually lays out in; the thumb/fill must follow the track, not that reported box.
#[test]
fn zoom_slider_thumb_stays_within_the_track_at_max() {
    let _g = config::use_test_config_dir();
    let album = first_album_name(&populated_state());
    let mut rt = open_artwork_crop(&album);

    // Drag the zoom slider far past its right edge, then release at max.
    let sl = rt
        .presented("artwork-crop-zoom")
        .expect("zoom slider renders")
        .0;
    let (cx, cy) = (sl[0] + sl[2] * 0.5, sl[1] + sl[3] * 0.5);
    let far_right = sl[0] + sl[2] + 400.0;
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_move(far_right, cy);
    rt.frame(0.0);
    rt.pointer_up(far_right, cy);
    rt.frame(0.0);

    let track = rt
        .presented("artwork-crop-zoom-track")
        .expect("track renders")
        .0;
    let fill = rt
        .presented("artwork-crop-zoom-fill")
        .expect("fill renders")
        .0;
    let knob = rt
        .presented("artwork-crop-zoom-knob")
        .expect("knob renders")
        .0;
    let track_right = track[0] + track[2];

    assert!(
        knob[0] + knob[2] <= track_right + 0.5,
        "at max zoom the thumb must stop at the track end, not past it: knob_right={} track_right={} (knob={knob:?} track={track:?}) (#720)",
        knob[0] + knob[2],
        track_right
    );
    assert!(
        fill[0] + fill[2] <= track_right + 0.5,
        "at max zoom the filled bar must not extend past the track: fill_right={} track_right={} (#720)",
        fill[0] + fill[2],
        track_right
    );
    // Still reaches the end (not under-shooting): the thumb's right edge sits at the track end.
    assert!(
        knob[0] + knob[2] >= track_right - 1.0,
        "at max zoom the thumb should reach the track end: knob_right={} track_right={}",
        knob[0] + knob[2],
        track_right
    );
}

/// Companion to #720 at the opposite end: dragging the zoom slider past its LEFT edge must leave
/// the thumb within the track (thumb at the track start, never overshooting out toward the `-`
/// cap). The track-width fix is symmetric, so the min end is safe the same way the max end is;
/// this guards it so a future regression that only broke one end still fails.
#[test]
fn zoom_slider_thumb_stays_within_the_track_at_min() {
    let _g = config::use_test_config_dir();
    let album = first_album_name(&populated_state());
    let mut rt = open_artwork_crop(&album);

    // Drag the zoom slider far past its left edge, then release at min.
    let sl = rt
        .presented("artwork-crop-zoom")
        .expect("zoom slider renders")
        .0;
    let (cx, cy) = (sl[0] + sl[2] * 0.5, sl[1] + sl[3] * 0.5);
    let far_left = sl[0] - 400.0;
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_move(far_left, cy);
    rt.frame(0.0);
    rt.pointer_up(far_left, cy);
    rt.frame(0.0);

    let track = rt
        .presented("artwork-crop-zoom-track")
        .expect("track renders")
        .0;
    let knob = rt
        .presented("artwork-crop-zoom-knob")
        .expect("knob renders")
        .0;
    let track_left = track[0];

    assert!(
        knob[0] >= track_left - 0.5,
        "at min zoom the thumb must not overshoot left of the track start: knob_left={} track_left={} (knob={knob:?} track={track:?}) (#720)",
        knob[0],
        track_left
    );
    // Reaches the start (not stuck mid-track): the thumb's left edge sits at the track start.
    assert!(
        knob[0] <= track_left + 1.0,
        "at min zoom the thumb should reach the track start: knob_left={} track_left={}",
        knob[0],
        track_left
    );
}

/// Cancelling the crop dialogue closes it and sets NO cover.
#[test]
fn edit_artwork_crop_cancel_sets_no_cover() {
    let _g = config::use_test_config_dir();
    let album_name = first_album_name(&populated_state());

    let mut rt = open_artwork_crop(&album_name);
    let album_id = album_identity_named(&rt.state, &album_name);
    assert!(rt.state.artwork_crop.is_some(), "the crop dialogue is open");

    click_key(&mut rt, "artwork-crop-cancel");
    assert!(
        rt.state.artwork_crop.is_none(),
        "cancel closes the crop dialogue"
    );
    assert!(
        rt.state
            .media
            .custom_path(&views::detail_page::entity_of_album(&album_id))
            .is_none(),
        "cancelling stored no cover"
    );
}

/// Albums get the SAME Edit Artwork path as artists: hovering the square album
/// hero reveals the pencil, and clicking it opens the manage dialogue (Change /
/// Cancel). Guards that `album_detail` wires the artwork target like
/// `artist_detail` does, so album covers can be changed the same way.
#[test]
fn hovering_an_album_hero_reveals_edit_artwork_and_opens_the_manage_dialogue() {
    let _g = config::use_test_config_dir();
    let mut s = populated_state();
    let album = first_album_name(&s);
    let album_id = album_identity_named(&s, &album);
    s.media
        .clear_custom(views::detail_page::entity_of_album(&album_id));
    s.route = Route::Album;
    s.open_album = Some(AlbumRef::by_name(&album));

    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);

    let overlay_opacity = |rt: &Runtime<State>| {
        rt.elements()
            .iter()
            .find(|e| e.key.as_deref() == Some("album-artwork-overlay"))
            .map(|e| e.opacity)
    };
    assert!(
        matches!(overlay_opacity(&rt), Some(o) if o < 0.01),
        "at rest the album Edit Artwork overlay is hidden, got {:?}",
        overlay_opacity(&rt)
    );

    // Hover the album cover -> the pencil overlay fades in.
    let (cx, cy) = rt
        .find("album-cover")
        .expect("the album hero cover is on screen");
    rt.pointer_move(cx, cy);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        matches!(overlay_opacity(&rt), Some(o) if o > 0.5),
        "hovering the album cover reveals Edit Artwork, got {:?}",
        overlay_opacity(&rt)
    );

    // Click the pencil -> the same manage dialogue (Change / Cancel) opens.
    click_key(&mut rt, "album-edit-artwork");
    rt.frame(0.0);
    assert!(
        rt.state.artwork_edit.is_some() && rt.find("artwork-edit-change").is_some(),
        "the album pencil opens the manage dialogue"
    );
}

/// The detail-hero Edit Artwork affordance is revealed ON HOVER (like the old
/// app), not parked in the actions row: the overlay rests at opacity 0 and
/// fades in while the pointer is over the cover. Guards the `hover_group`
/// wiring on the hero cover, without which the overlay never leaves opacity 0.
#[test]
fn hovering_an_artist_hero_reveals_the_edit_artwork_overlay() {
    let _g = config::use_test_config_dir();
    let mut s = populated_state();
    let artist = s
        .library
        .iter()
        .filter_map(|t| t.artist.as_deref().map(str::to_string))
        .find(|a| !a.is_empty())
        .expect("the testdata library has a named artist");
    // A plain avatar (no custom cover) so the hero is the circular
    // `artist-cover`, and sibling tests can't leave a cover behind.
    s.media
        .clear_custom(media::MediaEntity::Artist(artist.clone()));
    s.route = Route::Artist;
    s.open_artist = Some(artist);

    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);

    let overlay_opacity = |rt: &Runtime<State>| {
        rt.elements()
            .iter()
            .find(|e| e.key.as_deref() == Some("artist-artwork-overlay"))
            .map(|e| e.opacity)
    };
    assert!(
        matches!(overlay_opacity(&rt), Some(o) if o < 0.01),
        "at rest the Edit Artwork overlay is hidden, got {:?}",
        overlay_opacity(&rt)
    );

    // Move the pointer onto the hero cover: the overlay fades in.
    let (cx, cy) = rt
        .find("artist-cover")
        .expect("the artist hero cover is on screen");
    rt.pointer_move(cx, cy);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        matches!(overlay_opacity(&rt), Some(o) if o > 0.5),
        "hovering the cover reveals the Edit Artwork overlay, got {:?}",
        overlay_opacity(&rt)
    );
}

/// The whole artist-artwork journey end-to-end through the real `view`: open
/// an artist page, HOVER the cover to reveal Edit Artwork, click it, pick an
/// image, the crop dialogue opens, confirm it, the artist gains a stored
/// custom cover and the hero switches from the generated avatar to that image.
/// Ties together the hover reveal, the crop pipeline, and the cover store.
#[test]
fn e2e_artist_hover_edit_crop_sets_the_cover() {
    let _g = config::use_test_config_dir();
    let mut s = populated_state();
    let artist = s
        .library
        .iter()
        .filter_map(|t| t.artist.as_deref().map(str::to_string))
        .find(|a| !a.is_empty())
        .expect("the testdata library has a named artist");
    s.media
        .clear_custom(media::MediaEntity::Artist(artist.clone()));
    s.route = Route::Artist;
    s.open_artist = Some(artist.clone());

    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);

    // A plain avatar hero (no custom cover yet); its Edit Artwork overlay rests hidden.
    assert!(
        rt.find("artist-cover").is_some(),
        "the hero is the generated circular avatar"
    );
    let overlay_opacity = |rt: &Runtime<State>| {
        rt.elements()
            .iter()
            .find(|e| e.key.as_deref() == Some("artist-artwork-overlay"))
            .map(|e| e.opacity)
    };
    assert!(
        matches!(overlay_opacity(&rt), Some(o) if o < 0.01),
        "Edit Artwork rests hidden, got {:?}",
        overlay_opacity(&rt)
    );

    // 1. Hover the cover -> the Edit Artwork overlay fades in.
    let (cx, cy) = rt.find("artist-cover").unwrap();
    rt.pointer_move(cx, cy);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        matches!(overlay_opacity(&rt), Some(o) if o > 0.5),
        "hovering the cover reveals Edit Artwork, got {:?}",
        overlay_opacity(&rt)
    );

    // 2. Pencil -> the manage dialogue -> Change -> file dialog -> pick -> crop.
    click_key(&mut rt, "artist-edit-artwork");
    rt.frame(0.0);
    assert!(
        rt.state.artwork_edit.is_some(),
        "the pencil opens the manage dialogue"
    );
    rt.settle_all();
    rt.frame(0.0);
    click_key(&mut rt, "artwork-edit-change");
    rt.frame(0.0);
    let (kind, _opts) = rt.file_dialog().expect("Change opens an image file dialog");
    assert_eq!(kind, FileDialogKind::Open);
    rt.resolve_file_dialog(Some(write_temp_real_png())).unwrap();
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        rt.state.artwork_crop.is_some() && rt.find("artwork-crop-dialog").is_some(),
        "picking an image opens the crop dialogue"
    );

    // 3. Confirm the crop -> the artist gains a stored custom cover (a re-encoded PNG).
    click_key(&mut rt, "artwork-crop-confirm");
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        rt.state.artwork_crop.is_none(),
        "confirming closes the crop dialogue"
    );
    let stored = rt
        .state
        .media
        .custom_path(&media::MediaEntity::Artist(artist))
        .expect("the artist now has a stored custom cover");
    assert!(stored.exists(), "the stored cover file exists on disk");
    assert_eq!(
        stored.extension().and_then(|e| e.to_str()),
        Some("png"),
        "the stored cover is the re-encoded PNG crop"
    );

    // 4. The hero now renders the custom image, not the generated avatar.
    assert!(
        rt.find("artist-hero-image").is_some(),
        "the hero switched to the custom cover image"
    );
}

/// Deleting a cover lives in the MANAGE dialogue the pencil opens (not on the
/// hover overlay, not the crop step): with a cover already set, the dialogue
/// offers Delete, which clears the cover and closes. Without a cover, no Delete
/// control is shown (the manage snap scene's a11y sweep covers Change/Cancel).
#[test]
fn e2e_manage_dialogue_delete_clears_an_existing_cover() {
    let _g = config::use_test_config_dir();
    let album_name = first_album_name(&populated_state());

    let mut s = populated_state();
    let album_id = album_identity_named(&s, &album_name);
    // Pre-set a custom cover so the manage dialogue offers Delete.
    assert!(
        s.media.set_custom(
            views::detail_page::entity_of_album(&album_id),
            &write_temp_real_png()
        ),
        "the test PNG is a valid cover"
    );
    assert!(
        s.media
            .custom_path(&views::detail_page::entity_of_album(&album_id))
            .is_some()
    );
    s.route = Route::Album;
    s.open_album = Some(AlbumRef::by_name(&album_name));

    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);

    // The pencil opens the manage dialogue, which offers Delete (a cover is set).
    click_key(&mut rt, "album-edit-artwork");
    rt.frame(0.0);
    assert!(
        rt.state.artwork_edit.is_some(),
        "the pencil opens the manage dialogue"
    );
    assert!(
        rt.find("artwork-edit-delete").is_some(),
        "the dialogue offers Delete because a cover is set"
    );

    // Click Delete -> the cover is cleared and the dialogue closes.
    rt.settle_all();
    rt.frame(0.0);
    click_key(&mut rt, "artwork-edit-delete");
    rt.frame(0.0);
    assert!(
        rt.state.artwork_edit.is_none(),
        "deleting closes the dialogue"
    );
    assert!(
        rt.state
            .media
            .custom_path(&views::detail_page::entity_of_album(&album_id))
            .is_none(),
        "Delete cleared the custom cover"
    );
}

/// A temp library with two same-title editions in two folders (the Genshin
/// OST and its Chinese edition): two albums, two identities.
fn same_title_editions_library(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("soul_rune_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for (folder, title) in [("Footprints", "One"), ("Footprints CN", "Yi")] {
        let title_tag = format!("TITLE={title}");
        let tags = [
            "ALBUM=Footprints of the Traveler",
            "ARTIST=HOYO-MiX",
            "TRACKNUMBER=1",
            title_tag.as_str(),
        ];
        test_fixtures::put(
            &root,
            &format!("{folder}/01.flac"),
            &test_fixtures::flac_with_comments(&tags),
        );
    }
    root
}

fn editions(s: &State) -> Vec<covers::AlbumIdentity> {
    s.grouped_albums()
        .iter()
        .filter(|a| a.name == "Footprints of the Traveler")
        .map(|a| a.identity.clone())
        .collect()
}

/// An album's identity comes from its first track in disc/track order, not
/// from whichever track the library's sort axis lists first, so an album
/// split over side folders keeps one cover key under every sort.
#[test]
fn an_albums_identity_does_not_depend_on_the_library_order() {
    let root = std::env::temp_dir().join(format!("soul_rune_identity_sort_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for (file, n) in [("Side B/02.flac", "2"), ("Side A/01.flac", "1")] {
        let track_tag = format!("TRACKNUMBER={n}");
        let title_tag = format!("TITLE=Track {n}");
        test_fixtures::put(
            &root,
            file,
            &test_fixtures::flac_with_comments(&[
                "ALBUM=Split Sides",
                "ARTIST=Two Rooms",
                track_tag.as_str(),
                title_tag.as_str(),
            ]),
        );
    }
    let mut s = State::new(PlayerHandle::offline());
    let up = s.host.add_folder(&root).expect("scan");
    apply_watch(&mut s, up);
    let identity = |s: &State| {
        let albums = s.grouped_albums();
        let split: Vec<_> = albums.iter().filter(|a| a.name == "Split Sides").collect();
        assert_eq!(split.len(), 1, "one album across both folders");
        split[0].identity.clone()
    };
    let before = identity(&s);
    s.library.reverse();
    *s.albums_cache.borrow_mut() = None;
    assert_eq!(
        identity(&s),
        before,
        "the same identity in the reversed order"
    );
    assert!(before.is_located());
}

/// Drive the organizer's worker sequence over an already-scanned library in
/// `s`, exactly as [`organize_confirm`] does: snapshot the covers + move refs
/// while the source is live, apply the plan, journal the in-root moves, rescan
/// (adding `dest`), then re-key cross-root user data and carry the covers.
fn run_organize(
    s: &mut State,
    src: &std::path::Path,
    dest: &std::path::Path,
    template: &str,
    strategy: organize::Strategy,
) {
    let plan = organize_job::plan_import(src, dest, template, strategy);
    let carry = organize_cover_carry(s, &plan);
    let move_refs = organize_move_refs(s, &plan);
    let summary = organize_job::run_apply(&plan, |_| {});
    assert!(summary.failed.is_empty(), "{:?}", summary.failed);
    record_move_journals(&s.host.watched_folders(), &summary);
    let up = s.host.add_folder(dest).expect("rescan after organize");
    apply_watch(s, up);
    organize_cross_root_rekey(s, &move_refs, &summary);
    carry_album_covers(s, &carry, &plan);
}

/// Organize `src` (one album, "Carried", with a custom cover) into a fresh
/// destination with `strategy`, carrying the covers as the Apply worker
/// does, then rescan. Returns the state and the album's old identity.
fn organize_an_album_with_a_cover(
    tag: &str,
    strategy: organize::Strategy,
    template: &str,
) -> (State, covers::AlbumIdentity) {
    let base = std::env::temp_dir().join(format!(
        "soul_rune_organize_cover_{tag}_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&base);
    let (src, dest) = (base.join("src"), base.join("dest"));
    for n in ["1", "2"] {
        let track_tag = format!("TRACKNUMBER={n}");
        let disc_tag = format!("DISCNUMBER={n}");
        let title_tag = format!("TITLE=Track {n}");
        test_fixtures::put(
            &src,
            &format!("Some Folder/0{n}.flac"),
            &test_fixtures::flac_with_comments(&[
                "ALBUM=Carried",
                "ARTIST=Mover",
                "DISCTOTAL=2",
                track_tag.as_str(),
                disc_tag.as_str(),
                title_tag.as_str(),
            ]),
        );
    }
    let mut s = State::new(PlayerHandle::offline());
    let up = s.host.add_folder(&src).expect("scan the source");
    apply_watch(&mut s, up);
    let old = album_identity_named(&s, "Carried");
    assert!(s.media.set_custom(
        views::detail_page::entity_of_album(&old),
        &write_temp_real_png()
    ));

    run_organize(&mut s, &src, &dest, template, strategy);
    (s, old)
}

/// After an organize Move, the moved two-disc album (a new album root, so a
/// new identity) still shows the custom cover after the rescan, in either
/// layout (one folder, or a sub-folder per disc).
#[test]
fn an_organize_move_carries_the_custom_album_cover() {
    for template in ["artist-album", "artist-album+disc-folders"] {
        let tag = format!("move_{}", template.replace('+', "_"));
        let (s, old) = organize_an_album_with_a_cover(&tag, organize::Strategy::Move, template);
        assert_moved_cover(&s, &old, template);
    }
}

fn assert_moved_cover(s: &State, old: &covers::AlbumIdentity, template: &str) {
    let albums = s.grouped_albums();
    let carried: Vec<_> = albums.iter().filter(|a| a.name == "Carried").collect();
    assert_eq!(carried.len(), 1, "{template}: the album moved");
    assert_ne!(
        &carried[0].identity, old,
        "{template}: its album root changed"
    );
    assert!(
        s.media
            .custom_path(&views::detail_page::entity_of_album(&carried[0].identity))
            .is_some(),
        "{template}: the moved album keeps its cover"
    );
    assert!(
        s.media
            .custom_path(&views::detail_page::entity_of_album(old))
            .is_none(),
        "{template}: moved, not copied"
    );
}

/// After an organize Copy, both the source album and the copy show it.
#[test]
fn an_organize_copy_gives_the_copy_the_custom_album_cover_too() {
    let (s, old) = organize_an_album_with_a_cover("copy", organize::Strategy::Copy, "artist-album");
    let albums = s.grouped_albums();
    let carried: Vec<_> = albums.iter().filter(|a| a.name == "Carried").collect();
    assert_eq!(carried.len(), 2, "the source and the copy");
    assert!(carried.iter().any(|a| a.identity == old));
    assert!(
        carried.iter().all(|a| s
            .media
            .custom_path(&views::detail_page::entity_of_album(&a.identity))
            .is_some()),
        "both show the cover"
    );
}

/// A FLAC track tagged `ALBUM`/`TRACKNUMBER`/`TITLE` for the organize re-key
/// tests (artist fixed, so the organizer's `{AlbumArtist}` layout is stable).
fn flac_track(album: &str, n: &str) -> Vec<u8> {
    let album = format!("ALBUM={album}");
    let num = format!("TRACKNUMBER={n}");
    let title = format!("TITLE=Track {n}");
    test_fixtures::flac_with_comments(&[
        album.as_str(),
        "ARTIST=Mover",
        num.as_str(),
        title.as_str(),
    ])
}

/// The uids of the ghosts (vanished tracks) in `root`'s warm scan cache.
fn ghost_uids(s: &State, root: &std::path::Path) -> Vec<u32> {
    s.host
        .caches_snapshot()
        .iter()
        .find(|(k, _)| k.as_path() == root)
        .map_or_default(|(_, c)| c.ghosts().iter().map(|g| g.uid).collect())
}

/// Step 4: a custom album cover follows its album across an organize move. An
/// IN-ROOT move keeps the album uid (core's majority rule, via the move
/// journal), so the identity is unchanged and the carry is a no-op that keeps
/// the cover under the same key; a CROSS-ROOT move gives the album a fresh uid
/// under the destination, so the cover is RE-KEYED to it (the source loses it).
#[test]
fn cover_follows_an_in_root_move_without_rekey_and_a_cross_root_move_with_rekey() {
    let base = std::env::temp_dir().join(format!(
        "soul_rune_cover_carry_rework_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&base);

    // In-root: one managed root; re-organize a sub-folder back into it.
    let root = base.join("inroot");
    for n in ["1", "2"] {
        test_fixtures::put(
            &root,
            &format!("Incoming/0{n}.flac"),
            &flac_track("InRoot", n),
        );
    }
    let mut s = State::new(PlayerHandle::offline());
    let up = s.host.add_folder(&root).expect("scan the managed root");
    apply_watch(&mut s, up);
    let before = album_identity_named(&s, "InRoot");
    assert!(
        matches!(before, covers::AlbumIdentity::Uid { .. }),
        "the album is keyed by its uid"
    );
    assert!(s.media.set_custom(
        views::detail_page::entity_of_album(&before),
        &write_temp_real_png()
    ));
    run_organize(
        &mut s,
        &root.join("Incoming"),
        &root,
        "artist-album",
        organize::Strategy::Move,
    );
    let after = album_identity_named(&s, "InRoot");
    assert_eq!(
        after, before,
        "an in-root move keeps the album uid (so the cover carry is a no-op)"
    );
    assert!(
        s.media
            .custom_path(&views::detail_page::entity_of_album(&after))
            .is_some(),
        "the cover follows the in-root move, under the same identity"
    );

    // Cross-root: two roots; move the album A -> B.
    let (a, b) = (base.join("A"), base.join("B"));
    for n in ["1", "2"] {
        test_fixtures::put(
            &a,
            &format!("MoverFolder/0{n}.flac"),
            &flac_track("Xover", n),
        );
    }
    std::fs::create_dir_all(&b).unwrap();
    let mut s = State::new(PlayerHandle::offline());
    let up = s
        .host
        .set_folders(&[a.clone(), b.clone()])
        .expect("scan A and B");
    apply_watch(&mut s, up);
    let old = album_identity_named(&s, "Xover");
    assert!(s.media.set_custom(
        views::detail_page::entity_of_album(&old),
        &write_temp_real_png()
    ));
    run_organize(
        &mut s,
        &a.join("MoverFolder"),
        &b,
        "artist-album",
        organize::Strategy::Move,
    );
    let new = album_identity_named(&s, "Xover");
    assert_ne!(new, old, "a cross-root move gives the album a new uid");
    assert!(
        s.media
            .custom_path(&views::detail_page::entity_of_album(&new))
            .is_some(),
        "the cover is re-keyed to the destination identity"
    );
    assert!(
        s.media
            .custom_path(&views::detail_page::entity_of_album(&old))
            .is_none(),
        "re-keyed off the source identity, not duplicated"
    );
}

/// Step 3 (D4): a cross-root move re-keys the moved track's playlist entry to
/// its new destination identity and auto-purges EXACTLY the ghost it left in
/// the source, while an unrelated ghost in the source (a separately deleted
/// file) is left untouched and its playlist entry stays missing.
#[test]
fn a_cross_root_move_rekeys_playlists_and_covers_and_purges_only_that_ghost() {
    let base =
        std::env::temp_dir().join(format!("soul_rune_crossroot_rekey_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (a, b) = (base.join("A"), base.join("B"));
    test_fixtures::put(&a, "MoverFolder/01.flac", &flac_track("Mover", "1"));
    test_fixtures::put(&a, "StayerFolder/01.flac", &flac_track("Stayer", "1"));
    std::fs::create_dir_all(&b).unwrap();

    let mut s = State::new(PlayerHandle::offline());
    let up = s
        .host
        .set_folders(&[a.clone(), b.clone()])
        .expect("scan A and B");
    apply_watch(&mut s, up);

    let mover_id = s
        .library
        .iter()
        .find(|t| t.album.as_deref() == Some("Mover"))
        .expect("mover track")
        .id;
    let stayer_id = s
        .library
        .iter()
        .find(|t| t.album.as_deref() == Some("Stayer"))
        .expect("stayer track")
        .id;
    let mover_ref = s.host.persistent_ref(mover_id).expect("mover ref");
    let stayer_ref = s.host.persistent_ref(stayer_id).expect("stayer ref");
    assert_eq!(
        mover_ref.source_uid, stayer_ref.source_uid,
        "both tracks live under root A"
    );

    // A playlist referencing both tracks, and a custom cover on the Mover album.
    let pl = s.playlists.create("Mix");
    views::add_to_playlist::add_track_to_playlist(&mut s, mover_id, pl);
    views::add_to_playlist::add_track_to_playlist(&mut s, stayer_id, pl);
    let mover_album = album_identity_named(&s, "Mover");
    assert!(s.media.set_custom(
        views::detail_page::entity_of_album(&mover_album),
        &write_temp_real_png()
    ));

    // Delete Stayer's file and rescan A: it becomes an UNRELATED ghost in A.
    std::fs::remove_file(a.join("StayerFolder/01.flac")).unwrap();
    let up = s.host.rescan_sources().expect("rescan after delete");
    apply_watch(&mut s, up);
    assert!(
        ghost_uids(&s, &a).contains(&stayer_ref.uid),
        "the deleted Stayer track is a ghost in A"
    );

    // Organize-move the Mover album A -> B.
    run_organize(
        &mut s,
        &a.join("MoverFolder"),
        &b,
        "artist-album",
        organize::Strategy::Move,
    );

    // The Mover album is now under B with a fresh uid; its cover followed.
    let new_album = album_identity_named(&s, "Mover");
    let b_source_uid = match new_album {
        covers::AlbumIdentity::Uid { source_uid, .. } => source_uid,
        covers::AlbumIdentity::Path(_) => panic!("the moved album should have a uid"),
    };
    assert_ne!(b_source_uid, mover_ref.source_uid, "it moved to root B");
    assert!(
        s.media
            .custom_path(&views::detail_page::entity_of_album(&new_album))
            .is_some(),
        "the cover re-keyed to the destination album"
    );
    assert!(
        s.media
            .custom_path(&views::detail_page::entity_of_album(&mover_album))
            .is_none(),
        "the source album identity no longer holds the cover"
    );

    // Playlists: the Mover entry re-keyed to B (resolves live); the Stayer entry
    // is untouched (still A) and resolves missing.
    let entries = s
        .playlists
        .get(pl)
        .expect("playlist loaded")
        .entries
        .clone();
    assert_eq!(
        entries[0].track_ref.expect("mover entry ref").source_uid,
        b_source_uid,
        "the moved track's entry re-keyed to its destination source"
    );
    assert_eq!(
        entries[1].track_ref.expect("stayer entry ref").source_uid,
        stayer_ref.source_uid,
        "the unrelated deleted track's entry keeps its source"
    );
    let resolved = s.host.resolve_playlist(&entries);
    assert!(
        resolved.resolved[0].is_some(),
        "the moved track re-resolves live under its new identity"
    );
    assert!(
        resolved.resolved[1].is_none(),
        "the deleted track stays missing (its ghost was not purged)"
    );

    // Purge: EXACTLY the moved track's source ghost is gone; the unrelated one
    // (and no other) survives.
    let remaining = ghost_uids(&s, &a);
    assert!(
        !remaining.contains(&mover_ref.uid),
        "the moved track's source ghost was auto-purged"
    );
    assert!(
        remaining.contains(&stayer_ref.uid),
        "the unrelated ghost was NOT purged"
    );
}

/// Step 2: the move journal records only pairs with BOTH ends under one root
/// (an in-root move), root-relative and `/`-separated, taken from
/// `summary.moved_files` (so a failed/partial move that left a file in place,
/// absent from `moved_files`, is never recorded); a cross-root pair is not
/// journaled in either root.
#[test]
fn record_move_journals_records_only_in_root_moves_from_moved_files() {
    let base =
        std::env::temp_dir().join(format!("soul_rune_journal_record_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let (a, b) = (base.join("A"), base.join("B"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();

    let summary = organize::Summary {
        moved_files: vec![
            // In-root (both ends under A): recorded for A.
            (a.join("old/01.flac"), a.join("new/01.flac")),
            // Cross-root (A -> B): journaled in NEITHER root.
            (a.join("gone/02.flac"), b.join("here/02.flac")),
        ],
        // A failed file stays in `failed`, never in `moved_files`, so it is
        // never journaled.
        failed: vec![(a.join("stuck/03.flac"), "denied".into())],
        ..Default::default()
    };
    record_move_journals(&[a.clone(), b.clone()], &summary);

    let a_journal =
        std::fs::read_to_string(soul_player_host::journal::path(&a)).unwrap_or_default();
    assert!(
        a_journal.contains("old/01.flac\tnew/01.flac"),
        "the in-root move is recorded for A: {a_journal:?}"
    );
    assert!(
        !a_journal.contains("02.flac") && !a_journal.contains("03.flac"),
        "neither the cross-root pair nor a non-moved file is recorded: {a_journal:?}"
    );
    let b_journal =
        std::fs::read_to_string(soul_player_host::journal::path(&b)).unwrap_or_default();
    assert!(
        b_journal.is_empty(),
        "the cross-root pair is not journaled in B either: {b_journal:?}"
    );
    let _ = std::fs::remove_dir_all(&base);
}

/// The organizer's path attribution matches the host's `same_root`: a root
/// whose stored case differs from the on-disk case still strips/contains (on
/// Windows), a sibling is never confused for a child, and a destination nested
/// inside a source root stays IN-ROOT rather than being misclassified as
/// cross-root by the more-specific nested root.
#[test]
fn organize_move_path_helpers_are_case_insensitive_and_handle_nested_dests() {
    // Component-boundary: `rock` is never a prefix of `rockabilly`.
    assert!(
        rel_under(
            std::path::Path::new("/m/rock"),
            std::path::Path::new("/m/rockabilly/x")
        )
        .is_none()
    );
    assert!(!path_within(
        std::path::Path::new("/m/rockabilly/x"),
        std::path::Path::new("/m/rock")
    ));
    // A path equal to the root is "within" it but has no relative remainder.
    assert!(path_within(
        std::path::Path::new("/m/rock"),
        std::path::Path::new("/m/rock")
    ));
    assert!(
        rel_under(
            std::path::Path::new("/m/rock"),
            std::path::Path::new("/m/rock")
        )
        .is_none()
    );

    // Case-mismatched root prefix: the stored root is Mixed-case, the on-disk
    // path lower-case. On Windows (case-insensitive FS) they must still match.
    if cfg!(windows) {
        let root = PathBuf::from("D:/Music/Library");
        let file = PathBuf::from("D:/music/library/Artist/01.flac");
        assert_eq!(rel_under(&root, &file).as_deref(), Some("Artist/01.flac"));
        assert!(path_within(&file, &root));
        assert_eq!(
            containing_root(std::slice::from_ref(&root), &file),
            Some(&root)
        );
    }

    // Nested-dest: src under A, dst under A AND the nested root B = A/Organized.
    // The move stays within A, so it is IN-ROOT (not cross-root).
    let a = PathBuf::from("/lib");
    let b = PathBuf::from("/lib/Organized");
    let roots = vec![a, b.clone()];
    let src = PathBuf::from("/lib/Downloads/x.flac");
    let dst = PathBuf::from("/lib/Organized/Artist/x.flac");
    assert!(
        move_is_in_root(&roots, &src, &dst),
        "a destination nested in a source root is still an in-root move"
    );
    // `containing_root` still picks the most-specific root for a single path.
    assert_eq!(containing_root(&roots, &dst), Some(&b));
    // A genuine cross-root move over DISJOINT roots is not in-root.
    let disjoint = vec![PathBuf::from("/A"), PathBuf::from("/B")];
    assert!(!move_is_in_root(
        &disjoint,
        std::path::Path::new("/A/x.flac"),
        std::path::Path::new("/B/y.flac")
    ));
}

#[test]
fn same_title_editions_keep_separate_custom_covers() {
    let root = same_title_editions_library("same_title_covers");
    let mut s = State::new(PlayerHandle::offline());
    let up = s.host.add_folder(&root).expect("scan");
    apply_watch(&mut s, up);
    let eds = editions(&s);
    assert_eq!(eds.len(), 2, "two editions, two albums");
    assert_ne!(eds[0], eds[1]);
    let target = views::detail_page::ArtworkTarget::Album(eds[0].clone());
    assert!(target.set_cover(&mut s, &write_temp_real_png()));
    assert!(
        s.media
            .custom_path(&views::detail_page::entity_of_album(&eds[0]))
            .is_some()
    );
    assert!(
        s.media
            .custom_path(&views::detail_page::entity_of_album(&eds[1]))
            .is_none(),
        "the other edition keeps its own art"
    );
}

/// After an identity reset (a root's durable identity is lost, so a fresh cold
/// scan mints a new `source_uid`), a playlist entry that pointed at the OLD
/// `(source_uid, uid)` re-resolves BY FILE PATH and heals to the NEW `TrackRef`
/// (the same song, not missing). The one-time notice names the rebuilt root,
/// and a following NORMAL rescan (no reset) does not re-raise the notice.
#[test]
fn playlists_reattach_by_path_after_a_reset() {
    let root =
        std::env::temp_dir().join(format!("soul_rune_identity_reset_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for (file, n, title) in [
        ("Album/01.flac", "1", "Rise"),
        ("Album/02.flac", "2", "Fall"),
    ] {
        let track_tag = format!("TRACKNUMBER={n}");
        let title_tag = format!("TITLE={title}");
        test_fixtures::put(
            &root,
            file,
            &test_fixtures::flac_with_comments(&[
                "ALBUM=Resettable",
                "ARTIST=The Phoenix",
                track_tag.as_str(),
                title_tag.as_str(),
            ]),
        );
    }

    // First launch: scan, store two playlist entries, all keyed to the ORIGINAL
    // source_uid. (Config is this test thread's own temp dir, so the second
    // launch below shares the playlists on disk.)
    // v9 sorts by disc/track within an album, so library[0] is 01.flac (kept)
    // and library[1] is 02.flac (deleted before the reset below).
    let mut s1 = State::new(PlayerHandle::offline());
    let up = s1.host.add_folder(&root).expect("first scan");
    apply_watch(&mut s1, up);
    let (kept, deleted) = (s1.library[0].id, s1.library[1].id);
    let old_source_uid = s1.host.persistent_ref(kept).expect("a ref").source_uid;
    let pl = s1.playlists.create("My Mix");
    views::add_to_playlist::add_track_to_playlist(&mut s1, kept, pl);
    views::add_to_playlist::add_track_to_playlist(&mut s1, deleted, pl);
    drop(s1);

    // Delete the second track's file BEFORE the reset: after the cold rescan it
    // is simply absent (a cold scan has no prior, so it is no source's ghost), so
    // its entry must stay unavailable, never be falsely re-attached onto another
    // track.
    std::fs::remove_file(root.join("Album/02.flac")).unwrap();

    // Second launch (a fresh host over the same config): the durable identity is
    // gone, so a cold scan mints a NEW source_uid. The host's reset detection
    // emits `LibraryIdentityRebuilt` (modelled here: the event lands before the
    // scan's WatchUpdate), then the apply re-attaches by path.
    let mut s2 = State::new(PlayerHandle::offline());
    let up = s2
        .host
        .add_folder(&root)
        .expect("cold rescan mints a new source_uid");
    s2.apply(&Event::LibraryIdentityRebuilt { root: root.clone() });
    apply_watch(&mut s2, up);

    let new_source_uid = s2
        .host
        .persistent_ref(s2.library[0].id)
        .expect("a ref")
        .source_uid;
    assert_ne!(
        new_source_uid, old_source_uid,
        "the cold rescan minted a fresh namespace"
    );

    // The playlist entry healed onto the new identity and re-resolves to a live
    // track (not missing).
    let healed = s2.playlists.get(pl).expect("the playlist reloaded");
    assert_eq!(
        healed.entries[0]
            .track_ref
            .expect("a healed ref")
            .source_uid,
        new_source_uid,
        "the stale entry healed to the re-minted identity by path"
    );
    // The deleted track's entry is NOT falsely re-attached: its ref is untouched
    // (still the old identity, since nothing on disk matched it) and it resolves
    // unavailable, not healed onto the surviving track.
    assert_eq!(
        healed.entries[1]
            .track_ref
            .expect("the deleted entry keeps its ref")
            .source_uid,
        old_source_uid,
        "a deleted file's entry is not re-pointed at another track"
    );
    let resolved = s2.host.resolve_playlist(&healed.entries);
    assert!(
        resolved.resolved[0].is_some(),
        "the kept track re-resolves to a live track, not missing"
    );
    assert!(
        resolved.resolved[1].is_none(),
        "the deleted track stays unavailable, not falsely re-attached"
    );

    // The one-time notice names the rebuilt root; the re-attach one-shot is spent.
    assert_eq!(
        s2.identity_rebuilt_notice.as_deref(),
        Some(root.as_path()),
        "the one-time notice names the rebuilt root"
    );
    assert!(
        !s2.identity_reset_pending,
        "the re-attach one-shot is consumed"
    );

    // A following NORMAL rescan (unchanged source_uid) clears the one-time notice.
    let up = s2.host.rescan_sources().expect("a plain rescan");
    apply_watch(&mut s2, up);
    assert!(
        s2.identity_rebuilt_notice.is_none(),
        "a normal rescan clears the one-time notice"
    );
}

// ───────────────────────── v9 adoption e2e sweep (Task 12, spec §8) ─────────────
//
// These `e2e_*` tests exercise the user-visible 0b behaviours END TO END on a temp
// fixture library + this thread's throwaway config dir, driving the real host +
// config persistence + covers + playlists + missing model through `apply_watch`
// (the app's post-scan reconciliation entry point) and the app's own Sources /
// missing-files action functions. They complement the focused per-task tests by
// confirming the pieces cooperate on one real scan.
//
// The read-only real-library check and the strict `warm files_opened == 0`
// assertion (a core stat the `PlayerHandle` boundary does not surface) live in the
// host crate's `real_library_v9_cold_then_warm` `#[ignore]` test; here the warm
// relaunch is shown by uid stability + an empty reconciliation instead.

/// A fresh temp library dir unique to this test (process id + an atomic counter).
fn e2e_lib_dir(tag: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "soul_e2e_{tag}_{}_{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A host wired exactly as production wires it for the durable scan-state path:
/// the app's `FileScanState` persister over this thread's config dir, so identity
/// persists across a simulated restart (a fresh host on the same test thread shares
/// the config dir). Headless (`offline`), so no audio device is opened.
fn e2e_host_with_persister() -> PlayerHandle {
    let fss = config::FileScanState::new().expect("a test config dir");
    PlayerHandle::offline().with_persister(std::sync::Arc::new(fss))
}

/// Poll `cond` for up to ~3 s (journal truncate + metadata flush run on detached
/// workers).
fn e2e_wait_until(mut cond: impl FnMut() -> bool) -> bool {
    for _ in 0..300 {
        if cond() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    cond()
}

/// Write a FLAC with a leading (empty) ID3v2.3 tag before the `fLaC` marker, as
/// some rippers emit.
fn e2e_id3_prefixed_flac(comments: &[&str]) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(b"ID3");
    v.push(0x03); // v2.3
    v.push(0x00);
    v.push(0x00); // flags
    // synchsafe size 0 (empty tag body): four 7-bit bytes.
    v.extend_from_slice(&[0, 0, 0, 0]);
    v.extend_from_slice(&test_fixtures::flac_with_comments(comments));
    v
}

fn e2e_loud() -> TrackLoudness {
    TrackLoudness {
        integrated_lufs: -12.0,
        lra: 7.0,
        true_peak_dbtp: -1.0,
        plr: 10.0,
        dr: 11.0,
    }
}

/// A minimal stereo-16-bit PCM WAV (mirrors the host/backend test writers). Unlike
/// the tag-only `flac_with_comments` fixture, this carries real audio frames, so a
/// scan derives a matchable duration/content key: required to exercise the
/// MOVE / RELINK reconciliation (a rename or a reappearing copy is matched by
/// content).
fn e2e_wav(rate: u32, frames: u32) -> Vec<u8> {
    let channels: u16 = 2;
    let block_align = channels * 2;
    let byte_rate = rate * u32::from(block_align);
    let data_len = frames * u32::from(block_align);
    let mut v = Vec::new();
    v.extend_from_slice(b"RIFF");
    v.extend_from_slice(&(36 + data_len).to_le_bytes());
    v.extend_from_slice(b"WAVE");
    v.extend_from_slice(b"fmt ");
    v.extend_from_slice(&16u32.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&channels.to_le_bytes());
    v.extend_from_slice(&rate.to_le_bytes());
    v.extend_from_slice(&byte_rate.to_le_bytes());
    v.extend_from_slice(&block_align.to_le_bytes());
    v.extend_from_slice(&16u16.to_le_bytes());
    v.extend_from_slice(b"data");
    v.extend_from_slice(&data_len.to_le_bytes());
    v.resize(v.len() + data_len as usize, 0);
    v
}

/// Like [`e2e_wav`] but filled with a 440/660 Hz tone instead of silence, so a
/// scan derives a NON-ZERO content fingerprint (`audio_key`): a silent buffer
/// fingerprints to 0, which would skip the audio-key-keyed paths (loudness v2).
fn e2e_wav_tone(rate: u32, frames: u32) -> Vec<u8> {
    let channels: u16 = 2;
    let block_align = channels * 2;
    let byte_rate = rate * u32::from(block_align);
    let data_len = frames * u32::from(block_align);
    let mut v = Vec::new();
    v.extend_from_slice(b"RIFF");
    v.extend_from_slice(&(36 + data_len).to_le_bytes());
    v.extend_from_slice(b"WAVE");
    v.extend_from_slice(b"fmt ");
    v.extend_from_slice(&16u32.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&channels.to_le_bytes());
    v.extend_from_slice(&rate.to_le_bytes());
    v.extend_from_slice(&byte_rate.to_le_bytes());
    v.extend_from_slice(&block_align.to_le_bytes());
    v.extend_from_slice(&16u16.to_le_bytes());
    v.extend_from_slice(b"data");
    v.extend_from_slice(&data_len.to_le_bytes());
    for i in 0..frames {
        let t = i as f32 / rate as f32;
        let sample = ((2.0 * std::f32::consts::PI * 440.0 * t).sin()
            + 0.3 * (2.0 * std::f32::consts::PI * 660.0 * t).sin())
            * 12_000.0;
        let s = sample as i16;
        v.extend_from_slice(&s.to_le_bytes());
        v.extend_from_slice(&s.to_le_bytes());
    }
    v
}

/// The `(source_uid, uid)` ref set of the live library (the stable uid namespace).
fn e2e_ref_set(s: &State) -> std::collections::BTreeSet<(u64, u32)> {
    s.library
        .iter()
        .filter_map(|t| s.host.persistent_ref(t.id).map(|r| (r.source_uid, r.uid)))
        .collect()
}

/// First launch persists each root's identity durably BEFORE publishing; a second
/// launch over the same (durable) config dir reuses every uid (no re-mint) and
/// reconciles nothing. The identity lives in the config dir, not the library.
#[test]
fn e2e_a_second_launch_reuses_uids_and_ghosts_nothing() {
    let root = e2e_lib_dir("warm_restart");
    for (f, n, t) in [("A/01.flac", "1", "One"), ("A/02.flac", "2", "Two")] {
        test_fixtures::put(
            &root,
            f,
            &test_fixtures::flac_with_comments(&[
                "ALBUM=Warm",
                "ARTIST=Restart",
                &format!("TRACKNUMBER={n}"),
                &format!("TITLE={t}"),
            ]),
        );
    }

    // First launch.
    let mut s1 = State::new(e2e_host_with_persister());
    let up = s1
        .host
        .set_sources(&[(root.clone(), true)])
        .expect("first scan");
    apply_watch(&mut s1, up);
    assert_eq!(s1.library.len(), 2, "both tracks come up on first launch");
    let refs1 = e2e_ref_set(&s1);
    assert_eq!(refs1.len(), 2, "every track has a durable ref");

    // The identity is durable in the config dir (scan/<key>.identity), not the library.
    let scan_dir = config::soul_player_dir().unwrap().join("scan");
    let identity_file = e2e_wait_until(|| {
        std::fs::read_dir(&scan_dir)
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| e.path().extension().is_some_and(|x| x == "identity"))
    });
    assert!(
        identity_file,
        "the root's identity is persisted in the config dir"
    );
    assert!(
        !root.join(".soulidx").exists(),
        "no scan-state .soulidx leaks into the library"
    );
    drop(s1);

    // Second launch: a fresh host over the SAME config dir, seeded from the durable
    // scan state (exactly as `main` does at startup).
    let mut s2 = State::new(e2e_host_with_persister());
    s2.host.seed_caches(config::load_scan_state());
    let up = s2
        .host
        .set_sources(&[(root, true)])
        .expect("warm second scan");
    apply_watch(&mut s2, up);
    assert_eq!(
        e2e_ref_set(&s2),
        refs1,
        "the warm relaunch reuses every uid (no re-mint)"
    );
    assert!(
        s2.missing.is_empty(),
        "a clean warm relaunch ghosts nothing"
    );
    assert!(
        s2.missing_notice.is_none(),
        "no 'file missing' notice on a clean warm relaunch"
    );
}

/// Warm start: a relaunch publishes the persisted library index as the FIRST streaming
/// partial, so the restored library is browsable immediately, BEFORE the (warm) rescan
/// runs. Without it the library stays empty until the whole rescan completes, since a warm
/// root emits no streaming previews. Proven by DELETING the audio before the second launch:
/// the warm publish reads nothing from disk, so the three tracks can only come from the
/// persisted index.
#[test]
fn e2e_warm_start_publishes_the_library_before_the_rescan() {
    let root = e2e_lib_dir("warm_start_publish");
    for (f, n, t) in [
        ("A/01.flac", "1", "One"),
        ("A/02.flac", "2", "Two"),
        ("A/03.flac", "3", "Three"),
    ] {
        test_fixtures::put(
            &root,
            f,
            &test_fixtures::flac_with_comments(&[
                "ALBUM=Warm",
                "ARTIST=Start",
                &format!("TRACKNUMBER={n}"),
                &format!("TITLE={t}"),
            ]),
        );
    }

    // SESSION 1: scan, then persist the baked index (what `apply_and_save` does in the app).
    let mut s1 = State::new(e2e_host_with_persister());
    let up = s1
        .host
        .set_sources(&[(root.clone(), true)])
        .expect("first scan");
    apply_watch(&mut s1, up);
    assert_eq!(s1.library.len(), 3, "all three tracks on the first scan");
    config::persist_library_index(&s1.host.local_index_bytes());
    drop(s1);

    // Delete the audio: a genuine warm publish must read NOTHING from disk.
    std::fs::remove_dir_all(root.join("A")).unwrap();

    // SESSION 2: fresh host + State, root CONFIGURED but not scanned (the startup state).
    let mut s2 = State::new(e2e_host_with_persister());
    s2.host.configure_sources(&[(root.clone(), true)]);
    assert!(
        s2.library.is_empty(),
        "the window opens with an empty library"
    );

    // The warm-start preamble publishes the restored library as the first partial, before
    // any rescan runs, so Albums/Artists are populated immediately.
    let host = s2.host.clone();
    let mut partials: Vec<usize> = Vec::new();
    let published = warm_publish(&host, std::slice::from_ref(&root), &mut |views| {
        partials.push(views.len());
        apply_partial(&mut s2, views);
    });
    assert!(published, "the persisted index was published");
    assert_eq!(
        partials,
        vec![3],
        "the full library is shown in one shot, before any rescan"
    );
    assert_eq!(
        s2.library.len(),
        3,
        "State.library is populated before any scan ran (files are gone)"
    );
}

/// Warm start + browse pre-warm, end to end through the REAL top-level `view`: a relaunch
/// publishes the persisted index AND pre-warms the album grouping, so the first visit to
/// Albums paints the real GRID on the first frame, not a skeleton. The contrast is
/// `albums::tests::albums_shows_a_skeleton_until_the_off_thread_grouping_lands`, which never
/// pre-warms and so paints a skeleton first.
#[test]
fn e2e_warm_start_prewarms_so_first_albums_nav_is_instant() {
    use rune::{Env, Runtime, Tx};

    // SESSION 1: scan a small multi-album library, persist its baked index (as the app does).
    let root = e2e_lib_dir("prewarm");
    for (f, alb, n) in [
        ("Alpha/01.flac", "Alpha", "1"),
        ("Alpha/02.flac", "Alpha", "2"),
        ("Beta/01.flac", "Beta", "1"),
        ("Beta/02.flac", "Beta", "2"),
        ("Gamma/01.flac", "Gamma", "1"),
    ] {
        test_fixtures::put(
            &root,
            f,
            &test_fixtures::flac_with_comments(&[
                &format!("ALBUM={alb}"),
                "ARTIST=Various",
                &format!("TRACKNUMBER={n}"),
                &format!("TITLE=t{n}"),
            ]),
        );
    }
    let mut s1 = State::new(e2e_host_with_persister());
    let up = s1
        .host
        .set_sources(&[(root.clone(), true)])
        .expect("first scan");
    apply_watch(&mut s1, up);
    assert_eq!(s1.library.len(), 5);
    config::persist_library_index(&s1.host.local_index_bytes());
    drop(s1);

    // SESSION 2 (relaunch): fresh host, root configured but NOT scanned; warmer + media wired
    // as the running app wires them. Mount on Settings (a safe, library-independent route) so
    // the first frame paints before the warm publish fills the library.
    let mut s2 = State::new(e2e_host_with_persister());
    s2.host.configure_sources(&[(root.clone(), true)]);
    s2.warmer.wire();
    s2.media.wire(std::sync::Arc::new(|| {}));
    s2.route = crate::Route::Settings;

    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s2, crate::view, (1100.0, 900.0), env);
    rt.frame(0.0);

    // Startup warm publish (the real op's first step): publishes the library AND, via
    // `apply_partial`'s empty -> non-empty edge, kicks `prewarm_browse` for the grouping.
    let publish_roots = vec![root];
    rt.update(move |s: &mut State, _tx: &mut Tx| {
        let host = s.host.clone();
        let _ = warm_publish(&host, &publish_roots, &mut |views| apply_partial(s, views));
    });
    assert_eq!(
        rt.state.library.len(),
        5,
        "warm publish populated the library"
    );

    // Let the PRE-WARMED grouping land (it was scheduled at startup, not on the Albums nav).
    rt.update(|s: &mut State, _tx: &mut Tx| s.settle_warm());

    // Navigate to Albums and paint the FIRST frame: it must be the real grid, not a skeleton.
    rt.update(|s: &mut State, _tx: &mut Tx| s.route = crate::Route::Albums);
    rt.frame(1.0);

    let real_cards = rt
        .elements()
        .iter()
        .filter(|e| {
            e.key
                .as_deref()
                .is_some_and(|k| k.starts_with("album-") && k != "album-detail")
        })
        .count();
    let skeletons = rt
        .elements()
        .iter()
        .filter(|e| e.key.as_deref() == Some("skeleton-card"))
        .count();
    assert!(
        real_cards > 0,
        "the FIRST Albums frame shows the real grid because the grouping was pre-warmed at \
         startup, got {real_cards} cards"
    );
    assert_eq!(
        skeletons, 0,
        "no skeleton tiles on the first Albums frame (grouping pre-warmed), got {skeletons}"
    );
}

/// On the first v9 launch a pre-v9 single-blob scan cache is backed up (never
/// decoded) and a legacy path-keyed loudness entry is reconciled, all without
/// losing a track.
#[test]
fn e2e_first_launch_backs_up_the_v4_blob_and_reconciles_legacy_loudness() {
    let root = e2e_lib_dir("migrate");
    // A real-PCM track (a tone, not silence) so its scanned content key is non-zero
    // and the legacy->v2 loudness migration (keyed on the audio key) actually runs.
    let track = test_fixtures::put(&root, "Al/01.wav", &e2e_wav_tone(48_000, 96_000));
    // A pre-v9 single-blob scan cache and a legacy loudness line sit in the config dir.
    let sp = config::soul_player_dir().unwrap();
    std::fs::create_dir_all(&sp).unwrap();
    std::fs::write(sp.join("scan_caches.bin"), b"pre-v9-blob").unwrap();
    config::record_loudness(&track, &e2e_loud());
    assert!(
        config::loudness_cache_path().unwrap().exists(),
        "the legacy loudness file was written"
    );

    // First launch: load_scan_state backs up the v4 blob; the scan comes up; apply_watch
    // runs the covers/loudness reconciliation.
    let mut s = State::new(e2e_host_with_persister());
    s.host.seed_caches(config::load_scan_state()); // triggers the v4 blob backup
    let up = s.host.set_sources(&[(root, true)]).expect("first scan");
    apply_watch(&mut s, up);

    assert_eq!(
        s.library.len(),
        1,
        "the track imported (nothing lost in migration)"
    );
    assert!(
        !sp.join("scan_caches.bin").exists(),
        "the pre-v9 blob is renamed away, not decoded"
    );
    assert!(
        sp.join("scan_caches.v4.bak").exists(),
        "the pre-v9 blob is backed up"
    );
    // The real-PCM track has a non-zero content key, so the legacy path-keyed
    // loudness MUST migrate into the audio-key-keyed v2 cache (the migration path
    // under test here, not the unkeyable-kept fallback).
    let key = s
        .host
        .library_audio_keys()
        .into_iter()
        .find(|(p, _)| p == &track)
        .map_or(0, |(_, k)| k);
    assert_ne!(
        key, 0,
        "a real-PCM track yields a content audio key (so the v2-migration path runs)"
    );
    let migrated = config::load_loudness_v2()
        .into_iter()
        .find(|(k, _)| *k == key)
        .map(|(_, m)| m);
    assert!(
        migrated.is_some(),
        "the legacy loudness migrated to loudness.v2.tsv under the track's audio key"
    );
    assert_eq!(
        migrated.unwrap().integrated_lufs,
        e2e_loud().integrated_lufs,
        "the migrated v2 entry carries the recorded loudness value"
    );
}

/// Renaming a track's file on disk is reconciled as a MOVE: the playlist entry
/// still plays (its uid is unchanged) and no 'file missing' is raised.
#[test]
fn e2e_a_rename_keeps_the_playlist_playable_with_no_missing() {
    let root = e2e_lib_dir("rename");
    let old = test_fixtures::put(&root, "Al/track.wav", &e2e_wav(48_000, 96_000));
    let mut s = State::new(PlayerHandle::offline());
    let up = s.host.set_sources(&[(root.clone(), true)]).expect("scan");
    apply_watch(&mut s, up);
    assert_eq!(s.library.len(), 1);
    let id = s.library[0].id;
    let before_ref = s
        .host
        .persistent_ref_of_path(&old)
        .expect("the track has a uid before the rename");
    let pl = s.playlists.create("Mix");
    views::add_to_playlist::add_track_to_playlist(&mut s, id, pl);
    let entries = s.playlists.get(pl).unwrap().entries.clone();
    assert!(
        s.host.resolve_playlist(&entries).resolved[0].is_some(),
        "the entry plays before the rename"
    );

    // Rename on disk (what the watcher would see), then rescan.
    let renamed = root.join("Al/renamed.wav");
    std::fs::rename(&old, &renamed).unwrap();
    let up = s.host.rescan_sources().expect("rescan after rename");
    apply_watch(&mut s, up);

    assert_eq!(s.library.len(), 1, "still one track (a move, not a loss)");
    assert!(s.missing.is_empty(), "a rename produces no missing files");
    assert!(
        s.missing_notice.is_none(),
        "no 'file missing' notice for a rename"
    );
    // The move preserves the SAME uid (a move, not a new-identity re-add): the new
    // path carries the pre-rename ref and the old path no longer resolves.
    assert_eq!(
        s.host.persistent_ref_of_path(&renamed),
        Some(before_ref),
        "the renamed file keeps the pre-rename uid"
    );
    assert!(
        s.host.persistent_ref_of_path(&old).is_none(),
        "the old path no longer resolves after the move"
    );
    let entries = s.playlists.get(pl).unwrap().entries.clone();
    assert!(
        s.host.resolve_playlist(&entries).resolved[0].is_some(),
        "the playlist entry still resolves to the moved track (uid preserved)"
    );
}

/// Deleting a track lists it under Missing files and greys its playlist entry;
/// a copy reappearing in the root restores it (and the entry plays again); a
/// confirmed Forget purges it from the list while the playlist keeps the entry.
#[test]
fn e2e_delete_lists_missing_then_a_copy_restores_then_forget_purges() {
    let root = e2e_lib_dir("missing");
    let f = test_fixtures::put(&root, "Al/01.wav", &e2e_wav(48_000, 96_000));
    let mut s = State::new(PlayerHandle::offline());
    let up = s.host.set_sources(&[(root.clone(), true)]).expect("scan");
    apply_watch(&mut s, up);
    let id = s.library[0].id;
    let pl = s.playlists.create("Mix");
    views::add_to_playlist::add_track_to_playlist(&mut s, id, pl);

    // Delete the file; the rescan ghosts it; the app lists it as missing.
    std::fs::remove_file(&f).unwrap();
    let up = s.host.rescan_sources().expect("rescan after delete");
    apply_watch(&mut s, up);
    assert_eq!(
        s.missing.total(),
        1,
        "the deleted file is listed as missing"
    );
    let entries = s.playlists.get(pl).unwrap().entries.clone();
    assert!(
        s.host.resolve_playlist(&entries).resolved[0].is_none(),
        "the playlist entry is greyed (missing) while the file is gone"
    );

    // A copy reappears elsewhere in the root: the rescan relinks the ghost to it
    // (same content, uid kept), so the entry plays again.
    std::fs::write(root.join("Al/relocated.wav"), e2e_wav(48_000, 96_000)).unwrap();
    let up = s
        .host
        .rescan_sources()
        .expect("rescan after the copy reappears");
    apply_watch(&mut s, up);
    assert!(
        s.missing.is_empty(),
        "the relinked file clears the missing list"
    );
    let entries = s.playlists.get(pl).unwrap().entries.clone();
    assert!(
        s.host.resolve_playlist(&entries).resolved[0].is_some(),
        "the playlist entry plays again after the copy is relinked"
    );

    // Delete again, then Forget through the app's confirm flow: the ghost is purged
    // from the list, but the playlist keeps its entry (greyed, not deleted).
    std::fs::remove_file(root.join("Al/relocated.wav")).unwrap();
    let up = s.host.rescan_sources().unwrap();
    apply_watch(&mut s, up);
    assert_eq!(
        s.missing.total(),
        1,
        "missing again after the second delete"
    );
    ask_forget_missing_group(&mut s, 0);
    confirm_forget_missing(&mut s);
    assert!(
        s.missing.is_empty(),
        "Forget removes it from the missing list"
    );
    assert!(s.missing_error.is_none(), "the purge persisted cleanly");
    let kept = s.playlists.get(pl).unwrap().entries.clone();
    assert_eq!(kept.len(), 1, "the playlist entry is kept after Forget");
    assert!(
        s.host.resolve_playlist(&kept).resolved[0].is_none(),
        "the kept entry stays unplayable (greyed) after Forget"
    );
}

/// A rescan that inserts an album BEFORE a held track renumbers its volatile
/// TrackId; the `WatchUpdate` remap translates the held id to the same song.
#[test]
fn e2e_held_ids_survive_a_rescan_that_inserts_an_album_before_them() {
    let root = e2e_lib_dir("remap");
    test_fixtures::put(
        &root,
        "M/01.flac",
        &test_fixtures::flac_with_comments(&[
            "ALBUM=Mm",
            "ARTIST=Zz",
            "TRACKNUMBER=1",
            "TITLE=Mtrack",
        ]),
    );
    let mut s = State::new(PlayerHandle::offline());
    let up = s.host.set_sources(&[(root.clone(), true)]).expect("scan");
    apply_watch(&mut s, up);
    let old_id = s.library[0].id;
    let the_ref = s.host.persistent_ref(old_id).expect("a durable ref");

    // Insert an album that sorts before "Mm" (artist "Aa" < "Zz"), renumbering Mm.
    test_fixtures::put(
        &root,
        "A/01.flac",
        &test_fixtures::flac_with_comments(&[
            "ALBUM=Aa",
            "ARTIST=Aa",
            "TRACKNUMBER=1",
            "TITLE=Atrack",
        ]),
    );
    let up = s.host.rescan_sources().expect("rescan with the insert");
    let remapped = up.remap.as_ref().and_then(|r| r.get(old_id));
    apply_watch(&mut s, up);
    assert_eq!(s.library.len(), 2, "both albums present after the insert");

    let m_now = s
        .library
        .iter()
        .find(|t| s.host.persistent_ref(t.id) == Some(the_ref))
        .expect("Mm is still in the library under its stable ref");
    // The inserted album MUST renumber Mm's volatile id, or the test would not
    // exercise the remap at all.
    assert_ne!(
        old_id, m_now.id,
        "inserting an album before Mm must renumber its TrackId (else no remap to test)"
    );
    assert_eq!(
        remapped,
        Some(m_now.id),
        "the remap translates the held id to Mm's new id (follows the song, not the stale id)"
    );
}

/// The Albums page retrieves FRESH data after a scan: a rescan that adds an album is
/// reflected in the memoized grouping (`visible_albums` / `grouped_albums`), not served
/// stale from the fingerprint-keyed `visible_albums_cache`. This is the UI-projection
/// guarantee layered on `e2e_held_ids_survive_a_rescan_that_inserts_an_album_before_them`
/// (which covers the flat `s.library`): it exercises the whole-`Library` swap into a fresh
/// `Repository<MultiCatalog>` plus the memo invalidation, so opening Albums right after a
/// scan shows exactly what was just indexed. `apply_watch` does not clear the memo, so a
/// stale page would mean the library fingerprint failed to change across the swap.
#[test]
fn the_albums_page_reflects_a_scan_that_adds_an_album() {
    let root = e2e_lib_dir("albums-refresh");
    test_fixtures::put(
        &root,
        "Aa/01.flac",
        &test_fixtures::flac_with_comments(&["ALBUM=Aa", "ARTIST=Aa", "TRACKNUMBER=1", "TITLE=A1"]),
    );
    let mut s = State::new(PlayerHandle::offline());
    let up = s
        .host
        .set_sources(&[(root.clone(), true)])
        .expect("first scan");
    apply_watch(&mut s, up);
    // Prime the memo: the Albums page shows exactly the one scanned album.
    assert_eq!(
        s.visible_albums("").len(),
        1,
        "one album after the first scan"
    );
    assert_eq!(s.grouped_albums().len(), 1);

    // A second album lands on disk; rescan.
    test_fixtures::put(
        &root,
        "Bb/01.flac",
        &test_fixtures::flac_with_comments(&["ALBUM=Bb", "ARTIST=Bb", "TRACKNUMBER=1", "TITLE=B1"]),
    );
    let up = s.host.rescan_sources().expect("rescan with the new album");
    apply_watch(&mut s, up);

    // The fingerprint-keyed memo must refresh: the Albums page now shows BOTH albums,
    // not the single one cached from the first scan.
    assert_eq!(
        s.visible_albums("").len(),
        2,
        "the Albums page reflects the newly scanned album (memo refreshed, not stale)"
    );
    let names: Vec<String> = s.grouped_albums().iter().map(|a| a.name.clone()).collect();
    assert!(
        names.iter().any(|n| n == "Aa") && names.iter().any(|n| n == "Bb"),
        "both album names present after the rescan: {names:?}"
    );
}

/// Removing a local source drops BOTH its tracks from the library (so the Albums page
/// stops listing them) AND its row from the Sources list, leaving the other source
/// untouched. The read side goes through the same whole-`Library` swap as a rescan, so
/// this is the removal mirror of `the_albums_page_reflects_a_scan_that_adds_an_album`.
#[test]
fn removing_a_local_source_drops_its_tracks_and_its_row() {
    let a = e2e_lib_dir("rm-a");
    test_fixtures::put(
        &a,
        "Aa/01.flac",
        &test_fixtures::flac_with_comments(&["ALBUM=Aa", "ARTIST=Aa", "TRACKNUMBER=1", "TITLE=A1"]),
    );
    let b = e2e_lib_dir("rm-b");
    test_fixtures::put(
        &b,
        "Bb/01.flac",
        &test_fixtures::flac_with_comments(&["ALBUM=Bb", "ARTIST=Bb", "TRACKNUMBER=1", "TITLE=B1"]),
    );
    let mut s = State::new(PlayerHandle::offline());
    let up = s
        .host
        .set_sources(&[(a.clone(), true), (b, true)])
        .expect("scan both sources");
    apply_watch(&mut s, up);
    assert_eq!(
        s.visible_albums("").len(),
        2,
        "both albums before the remove"
    );
    assert_eq!(s.sources.len(), 2, "both source rows before the remove");

    // Remove source A.
    let up = s.host.remove_folder(&a).expect("remove source A");
    apply_watch(&mut s, up);

    // A's album leaves the Albums page; only B remains.
    let names: Vec<String> = s.grouped_albums().iter().map(|x| x.name.clone()).collect();
    assert_eq!(
        names,
        vec!["Bb".to_string()],
        "only B's album remains after removing A: {names:?}"
    );
    assert_eq!(
        s.visible_albums("").len(),
        1,
        "the Albums page drops the removed source's album"
    );
    // A's row is gone; B's stays (matched loosely so path normalisation can't flake it).
    let roots: Vec<String> = s
        .sources
        .iter()
        .map(|x| x.path.to_string_lossy().to_lowercase())
        .collect();
    assert_eq!(
        s.sources.len(),
        1,
        "exactly one source row after the remove"
    );
    assert!(
        roots.iter().all(|p| !p.contains("rm-a")),
        "the removed source row is gone: {roots:?}"
    );
    assert!(
        roots.iter().any(|p| p.contains("rm-b")),
        "the kept source row remains: {roots:?}"
    );
}

/// Disabling one of two local sources removes ITS tracks from the library (Albums page
/// stops listing them) while the other source stays, and the disabled source KEEPS its
/// row (marked not-enabled) rather than being removed; re-enabling brings its tracks
/// back. Complements `toggling_a_source_disables_it` (basic single-source disable to an
/// empty library) with the selective + restore path through the Albums projection.
#[test]
fn disabling_one_local_source_leaves_the_other_then_re_enabling_restores_it() {
    let a = e2e_lib_dir("dis-a");
    test_fixtures::put(
        &a,
        "Aa/01.flac",
        &test_fixtures::flac_with_comments(&["ALBUM=Aa", "ARTIST=Aa", "TRACKNUMBER=1", "TITLE=A1"]),
    );
    let b = e2e_lib_dir("dis-b");
    test_fixtures::put(
        &b,
        "Bb/01.flac",
        &test_fixtures::flac_with_comments(&["ALBUM=Bb", "ARTIST=Bb", "TRACKNUMBER=1", "TITLE=B1"]),
    );
    let mut s = State::new(PlayerHandle::offline());
    let up = s
        .host
        .set_sources(&[(a.clone(), true), (b, true)])
        .expect("scan both sources");
    apply_watch(&mut s, up);
    assert_eq!(
        s.visible_albums("").len(),
        2,
        "both albums while both sources are enabled"
    );

    // Disable A.
    let up = s
        .host
        .set_folder_enabled(&a, false)
        .expect("disable source A");
    apply_watch(&mut s, up);
    let names: Vec<String> = s.grouped_albums().iter().map(|x| x.name.clone()).collect();
    assert_eq!(
        names,
        vec!["Bb".to_string()],
        "disabling A leaves only B's album on the page: {names:?}"
    );
    assert_eq!(
        s.sources.len(),
        2,
        "a disabled source keeps its row (disable is not remove)"
    );
    assert!(
        s.sources
            .iter()
            .any(|x| { x.path.to_string_lossy().to_lowercase().contains("dis-a") && !x.enabled }),
        "A's row remains but is marked disabled"
    );

    // Re-enable A: its album returns.
    let up = s
        .host
        .set_folder_enabled(&a, true)
        .expect("re-enable source A");
    apply_watch(&mut s, up);
    assert_eq!(
        s.visible_albums("").len(),
        2,
        "re-enabling A restores its album to the Albums page"
    );
}

/// CROSS-REPO e2e: a streaming rescan (app -> host -> core `scan_many_incremental_streaming`)
/// publishes the library growing FOLDER-BY-FOLDER (`on_partial` fires once per source folder
/// with the cumulative views), and the final `WatchUpdate` carries the whole library. This
/// exercises the real core streaming path through the host against real files on disk.
#[test]
fn rescan_sources_streaming_fills_folder_by_folder_e2e() {
    let a = e2e_lib_dir("hstream_a");
    test_fixtures::put(
        &a,
        "Aa/01.flac",
        &test_fixtures::flac_with_comments(&["ALBUM=Aa", "ARTIST=Aa", "TRACKNUMBER=1", "TITLE=A1"]),
    );
    test_fixtures::put(
        &a,
        "Aa/02.flac",
        &test_fixtures::flac_with_comments(&["ALBUM=Aa", "ARTIST=Aa", "TRACKNUMBER=2", "TITLE=A2"]),
    );
    let b = e2e_lib_dir("hstream_b");
    test_fixtures::put(
        &b,
        "Bb/01.flac",
        &test_fixtures::flac_with_comments(&["ALBUM=Bb", "ARTIST=Bb", "TRACKNUMBER=1", "TITLE=B1"]),
    );
    let host = PlayerHandle::offline();
    host.set_sources(&[(a, true), (b, true)])
        .expect("configure the two sources");

    let mut partial_counts: Vec<usize> = Vec::new();
    let final_up = host
        .rescan_sources_streaming(&mut |views| partial_counts.push(views.len()))
        .expect("streaming rescan");

    assert_eq!(
        partial_counts,
        vec![2, 3],
        "the library is published folder-by-folder: folder A (2), then A+B (3): {partial_counts:?}"
    );
    assert_eq!(
        final_up.views.len(),
        3,
        "the final WatchUpdate carries the whole library"
    );
}

/// `apply_partial` grows the displayed library as streaming partials arrive, WITHOUT
/// clearing the scan UI (the scan is still running), and is monotonic (a smaller partial
/// never shrinks the view before it grows past the old count).
#[test]
fn apply_partial_grows_the_library_and_keeps_the_scan_ui() {
    let mut s = State::new(PlayerHandle::offline());
    s.scan_progress = Some(ScanProgress {
        phase: soul_player_host::ScanPhase::Extracting,
        done: 1,
        total: 3,
    });
    s.scanning_sources = vec![PathBuf::from("D:\\Music")];

    // A partial fills the (empty) library...
    apply_partial(&mut s, vec![album_track(0, "A1"), album_track(1, "A2")]);
    assert_eq!(s.library.len(), 2, "the partial fills the library");
    assert!(
        s.scan_progress.is_some() && !s.scanning_sources.is_empty(),
        "the scan UI stays while the scan is still running"
    );

    // ...a smaller partial is ignored (never shrinks)...
    apply_partial(&mut s, vec![album_track(0, "A1")]);
    assert_eq!(
        s.library.len(),
        2,
        "a smaller partial never shrinks the view"
    );

    // ...a larger partial grows it.
    apply_partial(
        &mut s,
        vec![
            album_track(0, "A1"),
            album_track(1, "A2"),
            album_track(2, "B1"),
        ],
    );
    assert_eq!(s.library.len(), 3, "a larger partial grows the view");
}

/// CROSS-REPO e2e through the APP primitive: `scan_in_background_streaming` (synchronous
/// in tests) drives the real host streaming scan, applies each partial, then the final.
/// The library ends complete, proving the whole app -> host -> core chain.
#[test]
fn scan_in_background_streaming_applies_partials_then_the_final_e2e() {
    let a = e2e_lib_dir("appstream_a");
    test_fixtures::put(
        &a,
        "Aa/01.flac",
        &test_fixtures::flac_with_comments(&["ALBUM=Aa", "ARTIST=Aa", "TRACKNUMBER=1", "TITLE=A1"]),
    );
    let b = e2e_lib_dir("appstream_b");
    test_fixtures::put(
        &b,
        "Bb/01.flac",
        &test_fixtures::flac_with_comments(&["ALBUM=Bb", "ARTIST=Bb", "TRACKNUMBER=1", "TITLE=B1"]),
    );
    let mut s = State::new(PlayerHandle::offline());
    let up = s
        .host
        .set_sources(&[(a, true), (b, true)])
        .expect("configure");
    apply_watch(&mut s, up);
    assert_eq!(
        s.library.len(),
        2,
        "both tracks present after the initial scan"
    );

    // Drive a streaming rescan through the app primitive (synchronous: applies partials
    // in order, then the final).
    crate::scan_in_background_streaming(
        &mut s,
        |host, on_partial| host.rescan_sources_streaming(on_partial),
        crate::apply_partial,
        apply_watch,
        crate::log_scan_error,
    );
    assert_eq!(
        s.library.len(),
        2,
        "the streaming rescan lands the full library through the app chain"
    );
}

/// CROSS-REPO e2e (Phase B): a fresh scan of a SINGLE folder streams WITHIN the folder -
/// the host publishes partials with intermediate track counts below the full total as
/// files are indexed, not just one publish at the end. Exercises the core cold
/// within-folder preview path through the host against real files.
#[test]
fn a_cold_single_folder_scan_streams_within_the_folder_e2e() {
    let root = e2e_lib_dir("within_folder_e2e");
    let host = PlayerHandle::offline();
    // Configure the (empty) folder first, so its prior cache has zero tracks: a later scan
    // of it is COLD (nothing to reconcile), which is when within-folder previews run.
    host.set_sources(&[(root.clone(), true)])
        .expect("configure the empty folder");
    // Drop 16 tracks in, then stream-scan.
    for n in 0..16 {
        test_fixtures::put(
            &root,
            &format!("Al/{n:02}.flac"),
            &test_fixtures::flac_with_comments(&[
                "ALBUM=Al",
                "ARTIST=Ar",
                "TRACKNUMBER=1",
                "TITLE=T",
            ]),
        );
    }
    let mut partial_counts: Vec<usize> = Vec::new();
    let final_up = host
        .rescan_sources_streaming(&mut |views| partial_counts.push(views.len()))
        .expect("streaming cold scan");

    assert_eq!(
        final_up.views.len(),
        16,
        "all 16 tracks in the final library"
    );
    assert!(
        partial_counts.iter().any(|&n| n > 0 && n < 16),
        "the folder fills WITHIN itself (intermediate counts below 16): {partial_counts:?}"
    );
    assert!(
        partial_counts.windows(2).all(|w| w[0] <= w[1]),
        "within-folder previews grow monotonically: {partial_counts:?}"
    );
}

/// CROSS-REPO e2e: ADDING a brand-new source streams it folder-by-folder (and within a large
/// folder), the add-source counterpart of `rescan_sources_streaming_fills_folder_by_folder_e2e`.
/// `add_folder_streaming` publishes the growing library DURING the first (cold) scan of the new
/// root, with intermediate counts below the full total, monotonically; the final `WatchUpdate`
/// carries the whole library and the source is left configured (exactly like the non-streaming
/// `add_folder`). This is the path the add-source menu now uses so a fresh add of a big library
/// fills the grid as it indexes instead of staying empty until the scan finishes.
#[test]
fn add_folder_streaming_fills_a_new_cold_source_folder_by_folder_e2e() {
    let root = e2e_lib_dir("add_stream_cold");
    // 16 tracks in one album: a COLD scan of the never-before-seen root streams within-folder
    // previews (the proven cadence of `a_cold_single_folder_scan_streams_within_the_folder_e2e`).
    for n in 0..16 {
        test_fixtures::put(
            &root,
            &format!("Al/{n:02}.flac"),
            &test_fixtures::flac_with_comments(&[
                "ALBUM=Al",
                "ARTIST=Ar",
                &format!("TRACKNUMBER={}", n + 1),
                &format!("TITLE=T{n}"),
            ]),
        );
    }
    let host = PlayerHandle::offline();
    let mut partial_counts: Vec<usize> = Vec::new();
    let final_up = host
        .add_folder_streaming(&root, &mut |views| partial_counts.push(views.len()))
        .expect("streaming add of a new source");

    assert_eq!(
        final_up.views.len(),
        16,
        "all 16 tracks in the final library"
    );
    assert_eq!(
        host.views().len(),
        16,
        "the new source is added and fully scanned"
    );
    assert_eq!(
        host.sources()
            .iter()
            .filter(|x| matches!(x.kind, SourceKind::Local { .. }))
            .count(),
        1,
        "the streamed-add leaves the new source configured, like a non-streaming add"
    );
    assert!(
        partial_counts.iter().any(|&n| n > 0 && n < 16),
        "the add fills progressively (intermediate counts below 16): {partial_counts:?}"
    );
    assert!(
        partial_counts.windows(2).all(|w| w[0] <= w[1]),
        "streaming partials grow monotonically: {partial_counts:?}"
    );
}

/// e2e (THE user scenario): a fresh player with no source adds one, and the Albums / Artists /
/// Tracks surfaces fill in PROGRESSIVELY as the scan indexes, rather than staying empty until it
/// finishes. Replays the growing streaming partials (what `add_folder_streaming` emits
/// folder-by-folder) through the real top-level `view` via `apply_partial` - the exact function
/// the streaming add applies each partial with - asserting the grid/rows GROW across frames from
/// empty to the full library, WHILE a scan is in flight (`scan_progress` set). The warmer is
/// left unwired, so the grouping builds synchronously and each frame paints the real grid.
#[test]
fn cold_add_fills_albums_artists_tracks_progressively_e2e() {
    use rune::Tx;

    // Cumulative partials, each adding a new album (and its artist): the shape a cold scan of a
    // multi-album source streams. `apply_partial` is monotonic by length, so each is kept.
    let p1 = vec![
        artist_album_track(0, "Ann", "Alpha"),
        artist_album_track(1, "Ann", "Alpha"),
    ];
    let mut p2 = p1.clone();
    p2.extend([
        artist_album_track(2, "Bea", "Beta"),
        artist_album_track(3, "Bea", "Beta"),
    ]);
    let mut p3 = p2.clone();
    p3.extend([
        artist_album_track(4, "Cat", "Gamma"),
        artist_album_track(5, "Cat", "Gamma"),
    ]);

    let mut s = State::new(PlayerHandle::offline());
    s.media.wire(std::sync::Arc::new(|| {})); // covers resolve; warmer stays UNWIRED => sync grouping
    s.route = Route::Albums;
    // A scan is running while the partials arrive (the add set it): the grid still fills.
    s.scan_progress = Some(ScanProgress {
        phase: soul_player_host::ScanPhase::Extracting,
        done: 1,
        total: 6,
    });
    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 900.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );

    // Count grid CARDS / list ROWS by their numeric-suffixed keys (`album-3`, `artist-2`,
    // `track-5`), so inner element keys (`album-detail`, `track-cover-5`, `track-title`, the
    // `*-skeleton-*` placeholders) never inflate the count.
    fn numeric_keyed(rt: &Runtime<State>, prefix: &str) -> usize {
        rt.elements()
            .iter()
            .filter(|e| {
                e.key.as_deref().is_some_and(|k| {
                    k.strip_prefix(prefix)
                        .is_some_and(|rest| rest.parse::<u32>().is_ok())
                })
            })
            .count()
    }

    rt.frame(0.0);
    assert_eq!(
        numeric_keyed(&rt, "album-"),
        0,
        "a fresh player with no source shows no album cards"
    );

    // Each partial lands and the Albums grid grows in the SAME frame (synchronous grouping).
    let mut album_counts = Vec::new();
    for p in [&p1, &p2, &p3] {
        let p = p.clone();
        rt.update(move |s: &mut State, _tx: &mut Tx| apply_partial(s, p));
        rt.frame(1.0);
        album_counts.push(numeric_keyed(&rt, "album-"));
    }
    assert_eq!(
        album_counts,
        vec![1, 2, 3],
        "the Albums grid fills folder-by-folder as partials arrive: {album_counts:?}"
    );

    // Artists fills too (one artist per album), end state after all partials.
    rt.update(|s: &mut State, _tx: &mut Tx| s.route = Route::Artists);
    rt.frame(1.0);
    assert_eq!(
        numeric_keyed(&rt, "artist-"),
        3,
        "the Artists grid shows all three artists once the partials landed"
    );

    // Tracks (the Library route is the songs list) fills; small enough that the virtualized
    // list renders every row.
    rt.update(|s: &mut State, _tx: &mut Tx| s.route = Route::Library);
    rt.frame(1.0);
    assert_eq!(
        numeric_keyed(&rt, "track-"),
        6,
        "all six track rows render once the library is full"
    );
    assert_eq!(rt.state.library.len(), 6, "the full library landed");
}

/// e2e through the EXACT call chain the add-source menu uses: `scan_in_background_streaming`
/// (synchronous in tests) driving `add_folder_streaming`, applying each partial via
/// `apply_partial` and finishing through `apply_and_save` (which persists the new source set).
/// Proves the whole app -> host -> core add path lands the full library, registers the source,
/// and persists it (`apply_and_save`, not `apply_watch`, because an ADD changes the set).
#[test]
fn cold_add_source_through_the_app_primitive_lands_full_e2e() {
    let root = e2e_lib_dir("app_add_stream");
    for (f, alb, art, n) in [
        ("Alpha/01.flac", "Alpha", "Ann", 1),
        ("Alpha/02.flac", "Alpha", "Ann", 2),
        ("Beta/01.flac", "Beta", "Bea", 1),
    ] {
        test_fixtures::put(
            &root,
            f,
            &test_fixtures::flac_with_comments(&[
                &format!("ALBUM={alb}"),
                &format!("ARTIST={art}"),
                &format!("TRACKNUMBER={n}"),
                &format!("TITLE=t{n}"),
            ]),
        );
    }
    let mut s = State::new(e2e_host_with_persister());
    assert!(s.library.is_empty(), "a fresh player has no library");

    let path = root.clone();
    crate::scan_in_background_streaming(
        &mut s,
        move |h, on_partial| h.add_folder_streaming(&path, on_partial),
        crate::apply_partial,
        apply_and_save,
        crate::log_scan_error,
    );

    assert_eq!(
        s.library.len(),
        3,
        "the streaming add lands the full library through the app -> host -> core chain"
    );
    assert_eq!(
        s.sources
            .iter()
            .filter(|x| matches!(x.kind, SourceKind::Local { .. }))
            .count(),
        1,
        "the new source is registered in the Sources list"
    );
    assert!(
        config::load_sources_with_enabled()
            .iter()
            .any(|(p, en)| *en && p == &root),
        "apply_and_save persisted the new source set (reloads on the same test-thread config dir)"
    );
}

/// Validation against the REAL library (opt-in): a cold add of E:/audio-library (or
/// `$SOUL_MEDIA_BENCH_LIB`) streams MANY growing partials, so a big first scan fills the grid as
/// it indexes. `#[ignore]` (needs the real library + is slow); run with `--ignored --exact`.
/// Standing policy: validate indexing/scan changes against the real library.
#[test]
#[ignore = "needs the real audio library on disk; slow"]
fn cold_add_streams_real_audio_library_e2e() {
    let root = std::env::var("SOUL_MEDIA_BENCH_LIB")
        .map_or_else(|_| PathBuf::from("E:/audio-library"), PathBuf::from);
    if !root.is_dir() {
        eprintln!("skipping cold_add_streams_real_audio_library_e2e: {root:?} is not a directory");
        return;
    }
    let host = PlayerHandle::offline();
    let mut partial_counts: Vec<usize> = Vec::new();
    let final_up = host
        .add_folder_streaming(&root, &mut |views| partial_counts.push(views.len()))
        .expect("streaming add of the real library");

    assert!(
        final_up.views.len() > 100,
        "the real library has many tracks, got {}",
        final_up.views.len()
    );
    assert!(
        partial_counts.len() >= 3,
        "a big cold add streams many partials, got {}",
        partial_counts.len()
    );
    assert!(
        partial_counts.windows(2).all(|w| w[0] <= w[1]),
        "partials grow monotonically"
    );
    assert!(
        partial_counts.iter().any(|&n| n < final_up.views.len()),
        "the library fills progressively (intermediate counts below the full total)"
    );
    eprintln!(
        "real cold add: {} partials, final {} tracks",
        partial_counts.len(),
        final_up.views.len()
    );
}

/// The genre grouping is async off the render path like albums/artists: a cold first read with
/// the warmer wired schedules an off-thread build and returns `None` (skeleton), NOT a
/// synchronous O(library) regroup on the UI thread (which froze the Home/Genres/Genre pages, and
/// re-froze after every loudness-sweep tick). `settle_warm` lands the build.
#[test]
fn grouped_genres_is_async_off_the_render_path_when_wired() {
    let mut s = State::new(PlayerHandle::offline());
    s.library = crate::perf::generators::synth_library(2_000);
    s.warmer.wire();
    assert!(
        s.grouped_genres_ready().is_none(),
        "a cold first read is async (skeleton), never a synchronous genre regroup on the UI thread",
    );
    s.settle_warm();
    assert!(
        s.grouped_genres_ready().is_some(),
        "the off-thread genre grouping lands via the warmer",
    );
}

/// e2e (the real wired-warmer scenario): navigation stays async (skeleton-first) EVEN while
/// a scan is live, so a first browse during a big library's scan never stalls on the UI
/// thread building the O(library) grouping (the nav-freeze fix). A cold first browse paints
/// a skeleton (`None`); the off-thread build then lands and `settle_warm` fills the grid, so
/// a scan's progress still shows up progressively, just off the UI thread.
#[test]
fn groupings_stay_async_even_during_a_scan_e2e() {
    let root = e2e_lib_dir("grouping_during_scan");
    test_fixtures::put(
        &root,
        "Aa/01.flac",
        &test_fixtures::flac_with_comments(&["ALBUM=Aa", "ARTIST=Aa", "TRACKNUMBER=1", "TITLE=A1"]),
    );
    test_fixtures::put(
        &root,
        "Bb/01.flac",
        &test_fixtures::flac_with_comments(&["ALBUM=Bb", "ARTIST=Bb", "TRACKNUMBER=1", "TITLE=B1"]),
    );
    let host = PlayerHandle::offline();
    let up = host.set_sources(&[(root, true)]).expect("scan");
    let mut s = State::new(host);
    s.warmer.wire(); // async off-thread warmer, exactly as the running app uses
    s.library = up.views;

    // MID-SCAN (a scan is live): a COLD first browse is async (skeleton, `None`), NOT a
    // synchronous O(library) build on the UI thread. This is the nav-freeze fix.
    s.scan_progress = Some(ScanProgress {
        phase: soul_player_host::ScanPhase::Extracting,
        done: 1,
        total: 2,
    });
    assert!(
        s.grouped_albums_ready().is_none(),
        "during a scan a cold first browse is async (skeleton first), never a UI-thread build"
    );
    assert!(
        s.grouped_artists_ready().is_none(),
        "and the artist grouping too"
    );
    // The off-thread builds land and fill the grid progressively, still mid-scan.
    s.settle_warm();
    assert_eq!(
        s.grouped_albums_ready().map(|g| g.len()),
        Some(2),
        "the album grouping fills in once the async build lands, still mid-scan"
    );
    assert_eq!(
        s.grouped_artists_ready().map(|g| g.len()),
        Some(2),
        "and the artist grouping too"
    );

    // NOT scanning: still async (unchanged).
    s.scan_progress = None;
    s.scanning_sources.clear();
    *s.albums_cache.borrow_mut() = None;
    assert!(
        s.grouped_albums_ready().is_none(),
        "without a scan the grouping is async (skeleton first)"
    );
    s.settle_warm();
    assert_eq!(
        s.grouped_albums_ready().map(|g| g.len()),
        Some(2),
        "and fills in once the async build lands"
    );
}

/// During a scan the Albums PAGE stays skeleton-first: the cold first frame paints placeholder
/// tiles (the grouping builds OFF the UI thread even while scanning), and once the off-thread
/// build lands the real grid replaces them. This is the scan-specific regression tripwire: the
/// ONLY difference from `albums::tests::albums_shows_a_skeleton_until_the_off_thread_grouping_lands`
/// is `scan_progress` being set, which before the nav-freeze fix forced a SYNCHRONOUS grid
/// (count == 0 cold) and now stays async (count > 0 cold).
///
/// Renders `albums_page` directly, like that sibling test: through the full `view` the albums
/// skeleton nests in the shell's scroll viewport, where rune's dup-key rename + growth-stack
/// layout make `skeleton-card` unqueryable (a rendering quirk, not the behaviour under test).
#[test]
fn the_albums_page_is_skeleton_first_during_a_scan() {
    fn test_view(s: &State, cx: &mut Cx<State>) -> El {
        let p = crate::current_palette(s, cx.system_dark());
        crate::views::albums::albums_page(s, &p, cx, cx.env().scale)
    }
    let skeleton_cards = |rt: &Runtime<State>| {
        rt.elements()
            .iter()
            .filter(|e| e.key.as_deref() == Some("skeleton-card"))
            .count()
    };
    let mut s = State::new(PlayerHandle::offline());
    s.library = (0..12u32)
        .map(|i| artist_album_track(i, &format!("Artist {}", i % 3), &format!("Album {}", i % 4)))
        .collect();
    s.warmer.wire();
    s.media.wire(std::sync::Arc::new(|| {}));
    s.route = Route::Albums;
    s.scan_progress = Some(ScanProgress {
        phase: soul_player_host::ScanPhase::Extracting,
        done: 1,
        total: 2,
    });
    let mut rt = Runtime::new(
        s,
        test_view,
        (1100.0, 900.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    // Cold first paint, mid-scan: the grouping is scheduled off the UI thread and not yet
    // pumped (no `settle_warm` yet), so the page paints skeleton tiles, never a sync-built grid.
    rt.frame(0.0);
    assert!(
        skeleton_cards(&rt) > 0,
        "during a scan the cold Albums page paints skeleton tiles, not a UI-thread-built grid"
    );
    // The off-thread grouping lands and the real grid replaces the skeleton, still mid-scan.
    rt.update(|s: &mut State, _tx: &mut Tx| s.settle_warm());
    rt.frame(1.0);
    assert_eq!(
        skeleton_cards(&rt),
        0,
        "the real Albums grid replaces the skeleton once the off-thread grouping lands, mid-scan"
    );
}

/// e2e (covers): while a streaming scan is running, `host.art` for a PREVIEW track resolves
/// against the preview library (so its cover loads), instead of the stale published library
/// (which would give the wrong path or none). Regression guard for the "art doesn't load on
/// streamed albums" bug.
#[test]
fn preview_cover_art_resolves_during_a_scan_e2e() {
    let root = e2e_lib_dir("preview_covers");
    let host = PlayerHandle::offline();
    // Configure the empty folder first, so the later scan is COLD (streams previews).
    host.set_sources(&[(root.clone(), true)])
        .expect("configure the empty folder");
    // Add tracks WITH embedded cover art.
    for n in 0..4 {
        test_fixtures::put(
            &root,
            &format!("Al/{n:02}.flac"),
            &test_fixtures::flac_with_comments_and_art(&[
                "ALBUM=Al",
                "ARTIST=Ar",
                "TRACKNUMBER=1",
                "TITLE=T",
            ]),
        );
    }
    let mut saw_partial = false;
    let mut art_ok_during_scan = false;
    host.rescan_sources_streaming(&mut |views| {
        saw_partial = true;
        if let Some(v) = views.first()
            && host.art(v.id).is_some()
        {
            art_ok_during_scan = true;
        }
    })
    .expect("streaming cold scan");
    assert!(saw_partial, "at least one preview landed");
    assert!(
        art_ok_during_scan,
        "cover art resolves for a preview track during the scan (via the preview library)"
    );
}

/// Stopping a scan cancels it (a safe no-op host-side when nothing is in flight) and clears
/// the scanning UI at once, so the Stop control responds immediately.
#[test]
fn stop_scan_cancels_the_scan_and_clears_the_scanning_ui() {
    let mut s = State::new(PlayerHandle::offline());
    s.scan_progress = Some(ScanProgress {
        phase: soul_player_host::ScanPhase::Extracting,
        done: 3,
        total: 10,
    });
    s.scanning_sources.push(std::path::PathBuf::from("/music"));

    crate::stop_scan(&mut s);

    assert!(
        s.scan_progress.is_none(),
        "the progress indicator is cleared"
    );
    assert!(
        s.scanning_sources.is_empty(),
        "the scanning rows are cleared"
    );
}

/// BENCHMARK: the UI-side cost of a streaming scan - the album grouping that is rebuilt
/// SYNCHRONOUSLY per partial while scanning (see `grouped_albums_ready`). `SOUL_BENCH_N`
/// sets the track count (default 5000). Prints the per-build time (one build per partial).
#[test]
#[ignore = "benchmark: per-partial grouping cost during a scan; run with --ignored --nocapture"]
fn bench_grouping_during_scan() {
    let n: usize = std::env::var("SOUL_BENCH_N")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(5000);
    let albums = (n / 10).max(1); // ~10 tracks per album
    let artists = (albums / 4).max(1);
    let mut s = State::new(PlayerHandle::offline());
    s.library = (0..n as u32)
        .map(|i| {
            artist_album_track(
                i,
                &format!("Artist {}", i as usize % artists),
                &format!("Album {}", i as usize % albums),
            )
        })
        .collect();

    // The sync grouping is what runs per partial during a scan: force a cold rebuild each
    // iteration (as a changing library does) and time it.
    let iters = 20u32;
    let t = std::time::Instant::now();
    for _ in 0..iters {
        *s.albums_cache.borrow_mut() = None;
        let g = s.grouped_albums();
        std::hint::black_box(&g);
    }
    let ms = t.elapsed().as_secs_f64() * 1000.0;
    println!(
        "\ngrouping during scan (n={n} tracks, {albums} albums):\n  \
         grouped_albums: {:.2} ms/build  (one sync build per partial, {iters} iters)\n",
        ms / iters as f64
    );
}

/// A FLAC carrying a leading ID3v2 tag is either imported (and then keeps its uid
/// across a rescan) or reported as skipped: never silently lost.
#[test]
fn e2e_an_id3_prefixed_flac_is_imported_or_skipped_with_a_stable_uid() {
    let root = e2e_lib_dir("id3flac");
    let id3_path = test_fixtures::put(
        &root,
        "Al/01.flac",
        &e2e_id3_prefixed_flac(&["ALBUM=ID3", "ARTIST=Prefixed", "TRACKNUMBER=1", "TITLE=Odd"]),
    );
    // A plain companion so the library is never empty regardless of the above.
    test_fixtures::put(
        &root,
        "Al/02.flac",
        &test_fixtures::flac_with_comments(&[
            "ALBUM=ID3",
            "ARTIST=Prefixed",
            "TRACKNUMBER=2",
            "TITLE=Plain",
        ]),
    );
    let mut s = State::new(PlayerHandle::offline());
    let up = s.host.set_sources(&[(root, true)]).expect("scan");
    apply_watch(&mut s, up);

    match s.host.persistent_ref_of_path(&id3_path) {
        Some(r) => {
            // Imported: its uid is stable across a rescan.
            let up = s.host.rescan_sources().expect("rescan");
            apply_watch(&mut s, up);
            assert_eq!(
                s.host.persistent_ref_of_path(&id3_path),
                Some(r),
                "the ID3-prefixed FLAC keeps its uid across a rescan"
            );
        }
        None => {
            // Not imported: the plain companion still imported (nothing silently lost)
            // and the un-imported file MUST be reported as skipped, never silently
            // dropped (the "or skipped" half of the brief).
            assert!(
                s.library
                    .iter()
                    .any(|t| t.title.as_deref() == Some("Plain")),
                "the plain companion imported"
            );
            assert!(
                s.skip_notice.is_some(),
                "an un-imported file is surfaced as a skip notice, not silently dropped"
            );
        }
    }
}

/// The organizer's in-root move records the journal so the scan keeps the track's
/// uid (not a ghost + fresh uid); the album cover and the playlist entry follow,
/// and the journal is truncated once the identity is persisted.
#[test]
fn e2e_an_in_root_move_keeps_uid_cover_and_playlist_via_the_journal() {
    let root = e2e_lib_dir("in_root_move");
    let old = test_fixtures::put(
        &root,
        "old/01.flac",
        &test_fixtures::flac_with_comments(&[
            "ALBUM=Moved",
            "ARTIST=Org",
            "TRACKNUMBER=1",
            "TITLE=Track",
        ]),
    );
    let mut s = State::new(PlayerHandle::offline());
    let up = s.host.set_sources(&[(root.clone(), true)]).expect("scan");
    apply_watch(&mut s, up);
    let id = s.library[0].id;
    let before_ref = s.host.persistent_ref(id).expect("a durable ref");
    let pl = s.playlists.create("Mix");
    views::add_to_playlist::add_track_to_playlist(&mut s, id, pl);
    let album = album_identity_named(&s, "Moved");
    assert!(
        s.media.set_custom(
            views::detail_page::entity_of_album(&album),
            &write_temp_real_png()
        ),
        "set a custom album cover"
    );

    // Simulate the organizer's in-root move: hold rescans, move on disk, record the journal.
    {
        let _hold = s.host.hold_rescans(std::slice::from_ref(&root));
        std::fs::create_dir_all(root.join("new")).unwrap();
        std::fs::rename(&old, root.join("new/01.flac")).unwrap();
        soul_player_host::journal::record(&root, &[("old/01.flac", "new/01.flac")]).unwrap();
    }
    // The organizer recorded the (old, new) pair in the root's move journal BEFORE
    // the rescan: this is what lets the scan keep the uid instead of ghosting it.
    assert!(
        std::fs::read_to_string(soul_player_host::journal::path(&root))
            .is_ok_and(|s| s.contains("old/01.flac\tnew/01.flac")),
        "the move journal records the (old, new) pair before the rescan consumes it"
    );
    let up = s
        .host
        .rescan_sources()
        .expect("rescan reconciles the journal");
    apply_watch(&mut s, up);

    // The uid is preserved (journal move, not a ghost + new uid).
    assert_eq!(
        s.host.persistent_ref_of_path(&root.join("new/01.flac")),
        Some(before_ref),
        "the moved track keeps its uid via the journal"
    );
    assert!(s.missing.is_empty(), "an in-root move ghosts nothing");
    // The album cover follows (an in-root move keeps the album uid).
    let album_now = album_identity_named(&s, "Moved");
    assert!(
        s.media
            .has_custom(&views::detail_page::entity_of_album(&album_now)),
        "the custom album cover follows the in-root move"
    );
    // The playlist entry still plays.
    let entries = s.playlists.get(pl).unwrap().entries.clone();
    assert!(
        s.host.resolve_playlist(&entries).resolved[0].is_some(),
        "the playlist entry still plays after the move"
    );
    // The journal is truncated once the identity persisted (on a detached worker).
    assert!(
        e2e_wait_until(
            || std::fs::read(soul_player_host::journal::path(&root)).map_or(true, |b| b.is_empty())
        ),
        "the move journal is truncated after the scan persisted the identity"
    );
}

/// A RAW filesystem move across source roots (NOT the organizer, so no journal
/// hint) is reconciled as missing-in-A + added-in-B: the file surfaces as a ghost
/// in root A (for the Missing-files flow, manual relink/forget) and a brand-new
/// track under root B's own `source_uid`. There is no hint-driven cross-root
/// re-key (Task 10 interface (c) is deferred): the destination is a new identity,
/// and A's ghost is never auto-purged.
#[test]
fn e2e_a_raw_cross_root_move_is_missing_in_a_and_added_in_b_no_auto_rekey() {
    let a = e2e_lib_dir("xroot_a");
    let b = e2e_lib_dir("xroot_b");
    let f = test_fixtures::put(&a, "01.wav", &e2e_wav(48_000, 96_000));
    let mut s = State::new(PlayerHandle::offline());
    let up = s
        .host
        .set_sources(&[(a.clone(), true), (b.clone(), true)])
        .expect("scan both roots");
    apply_watch(&mut s, up);
    assert_eq!(s.library.len(), 1, "one track, in root A");
    let a_ref = s.host.persistent_ref(s.library[0].id).expect("a ref in A");

    // A raw cross-root move on disk (no organizer, no journal).
    std::fs::rename(&f, b.join("01.wav")).unwrap();
    let up = s.host.rescan_sources().expect("rescan both roots");
    apply_watch(&mut s, up);

    // The track now lives in B under B's own source_uid: a new identity, not a re-key.
    assert_eq!(s.library.len(), 1, "the track now lives in root B");
    let b_ref = s.host.persistent_ref(s.library[0].id).expect("a ref in B");
    assert_ne!(
        b_ref.source_uid, a_ref.source_uid,
        "root B is a separate source: the destination is a new identity, not re-keyed from A"
    );
    // Root A is left with a ghost the user relinks or forgets (never auto-purged).
    let ghosts = s.host.ghosts();
    assert!(
        ghosts
            .iter()
            .any(|g| g.root == a && g.source_uid == a_ref.source_uid && g.uid == a_ref.uid),
        "the moved-away file is a ghost in root A (surfaced via the Missing-files flow)"
    );
    assert_eq!(
        s.missing.total(),
        1,
        "exactly the one cross-root-moved file is listed as missing"
    );
}

/// A scan in progress keeps the source set incomplete: its albums may be
/// about to appear.
#[test]
fn a_running_scan_keeps_the_source_set_incomplete() {
    let mut s = State::new(PlayerHandle::offline());
    assert!(source_set_complete(&s));
    s.scan_progress = Some(ScanProgress {
        phase: soul_player_host::ScanPhase::Extracting,
        done: 1,
        total: 2,
    });
    assert!(!source_set_complete(&s), "a scan in progress");
    s.scan_progress = None;
    s.startup_scan_pending = true;
    assert!(!source_set_complete(&s), "the startup scan has not landed");
}

/// The source set is complete only when nothing is connecting or
/// reconnecting, every listed source is enabled and reachable, and every
/// configured remote is listed.
#[test]
fn source_set_completeness_tracks_offline_disabled_and_pending_sources() {
    let mut s = State::new(PlayerHandle::offline());
    assert!(source_set_complete(&s));
    s.sources = vec![online_remote_status("http://a.test")];
    s.remote_urls = vec!["http://a.test".to_string()];
    assert!(source_set_complete(&s));
    s.remote_urls = vec!["http://a.test/".to_string()];
    assert!(
        source_set_complete(&s),
        "a persisted URL with a trailing slash is the same listed remote"
    );
    s.remote_urls = vec!["http://a.test".to_string(), "http://b.test".to_string()];
    assert!(
        !source_set_complete(&s),
        "a configured remote not listed yet"
    );
    s.remote_urls.pop();
    s.sources[0].enabled = false;
    assert!(!source_set_complete(&s), "a disabled source");
    s.sources = vec![offline_remote_status("http://a.test")];
    assert!(!source_set_complete(&s), "an offline source");
    s.sources = vec![online_remote_status("http://a.test")];
    s.remote_reconnecting = vec!["http://a.test".to_string()];
    assert!(!source_set_complete(&s), "a reconnect in flight");
    s.remote_reconnecting.clear();
    s.remote_connecting = true;
    assert!(!source_set_complete(&s), "a connect in flight");
}

/// While an album's identity is only its title (its track did not resolve in
/// the host), its artwork editor is not offered, so an edit can never land
/// under a key every same-title album shares.
#[test]
fn the_album_artwork_editor_is_not_offered_for_an_unlocated_album() {
    let mut s = State::new(PlayerHandle::offline()); // no host library: unlocated
    s.library = vec![TrackView {
        id: 1,
        title: Some("One".to_string()),
        album: Some(std::sync::Arc::from("Box")),
        album_key: crate::views::albums::test_album_key(Some("Box")),
        ..Default::default()
    }];
    let album = s.grouped_albums()[0].clone();
    assert!(!album.identity.is_located());
    assert!(
        !views::detail_page::ArtworkTarget::Album(album.identity.clone())
            .set_cover(&mut s, &write_temp_real_png()),
        "saving under the title-only key is refused"
    );
    s.route = Route::Album;
    s.open_album = Some(album.open_ref());
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert!(rt.find("album-tracks").is_some(), "the album page rendered");
    assert!(
        rt.find("album-edit-artwork").is_none(),
        "no Edit Artwork for an unlocated album"
    );
}

/// The Keyboard-tab playback shortcuts actually fire through the real key
/// path: Ctrl+Space/Right/Left/M each send their transport Command, and
/// Ctrl+Up raises the volume. Guards that the `ev.mods.ctrl` arms in
/// `handle_key` stay wired (and keep winning over the plain arms).
#[test]
fn ctrl_playback_shortcuts_drive_the_transport() {
    let s = State::new(PlayerHandle::recording());
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.on_key = Some(handle_key);
    rt.frame(0.0);
    let ctrl = |key: Key| KeyEvent {
        key,
        mods: Mods {
            ctrl: true,
            ..Mods::default()
        },
    };
    // Start below max so Ctrl+Up has headroom (the default sits at 1.0).
    rt.state.volume = 0.5;
    let before = rt.state.volume;
    rt.key(ctrl(Key::Text(" ".to_string())));
    rt.key(ctrl(Key::Right));
    rt.key(ctrl(Key::Left));
    rt.key(ctrl(Key::Text("m".to_string())));
    rt.key(ctrl(Key::Up));
    rt.frame(0.0);

    let cmds = rt.state.host.recorded_commands();
    assert!(
        cmds.contains(&Command::TogglePlay),
        "Ctrl+Space toggles play, got {cmds:?}"
    );
    assert!(cmds.contains(&Command::Next), "Ctrl+Right skips to next");
    assert!(cmds.contains(&Command::Prev), "Ctrl+Left skips to previous");
    assert!(cmds.contains(&Command::ToggleMute), "Ctrl+M toggles mute");
    assert!(rt.state.volume > before, "Ctrl+Up raises the volume");
}

fn plain(key: Key) -> KeyEvent {
    KeyEvent {
        key,
        mods: Mods::default(),
    }
}
fn ctrl_ev(key: Key) -> KeyEvent {
    KeyEvent {
        key,
        mods: Mods {
            ctrl: true,
            ..Mods::default()
        },
    }
}

/// E2E: rebinding a shortcut in the Keyboard pane actually changes what the key does,
/// and it survives a restart. Clicks the Play/Pause pill to start listening, presses a
/// plain `P` to capture it, then `P` drives play/pause while the old Ctrl+Space no longer
/// does, and a fresh `State` off the same config keeps the override.
#[test]
fn rebinding_a_shortcut_in_the_pane_changes_what_the_key_does() {
    use crate::shortcuts::ShortcutAction;
    let _g = config::use_test_config_dir();
    config::save_keybinds(&std::collections::HashMap::new()); // clean slate
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = State::new(PlayerHandle::recording());
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Keyboard;
    let mut rt = Runtime::new(s, view, (1100.0, 900.0), env);
    rt.on_key = Some(handle_key);
    rt.frame(0.0);

    // Click the Play/Pause pill → that row listens for a new key.
    click_key(&mut rt, "kbd-add-play-pause");
    rt.frame(0.0);
    assert_eq!(rt.state.kbd_capturing, Some(ShortcutAction::PlayPause));

    // Press plain P → captured, listening ends, the binding is no longer the default.
    rt.key(plain(Key::Text("p".to_string())));
    rt.frame(0.0);
    assert_eq!(
        rt.state.kbd_capturing, None,
        "a captured key ends listening"
    );
    assert!(
        !rt.state.shortcuts.is_default(ShortcutAction::PlayPause),
        "Play/Pause was rebound"
    );

    // P now toggles play; the original Ctrl+Space STILL does too. Capturing a key ADDS a
    // binding rather than replacing it, so an action can hold several chords.
    let base = rt.state.host.recorded_commands().len();
    rt.key(plain(Key::Text("p".to_string())));
    rt.frame(0.0);
    let cmds = rt.state.host.recorded_commands();
    assert_eq!(cmds.len(), base + 1, "P toggles play now");
    assert_eq!(cmds.last(), Some(&Command::TogglePlay));
    let base = rt.state.host.recorded_commands().len();
    rt.key(ctrl_ev(Key::Text(" ".to_string())));
    rt.frame(0.0);
    assert_eq!(
        rt.state.host.recorded_commands().len(),
        base + 1,
        "the original Ctrl+Space binding still toggles play"
    );
    assert_eq!(
        rt.state.host.recorded_commands().last(),
        Some(&Command::TogglePlay)
    );

    // Persisted: a simulated restart off the same config reads the override back.
    let s2 = State::new(PlayerHandle::offline());
    assert!(
        !s2.shortcuts.is_default(ShortcutAction::PlayPause),
        "the rebind survives a restart"
    );
}

/// A rebind to a key another action already owns is refused (the old binding stays) and
/// the clash is noted, so two actions never share a chord.
#[test]
fn a_conflicting_rebind_is_refused_and_noted() {
    use crate::shortcuts::ShortcutAction;
    let _g = config::use_test_config_dir();
    config::save_keybinds(&std::collections::HashMap::new());
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = State::new(PlayerHandle::recording());
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Keyboard;
    let mut rt = Runtime::new(s, view, (1100.0, 900.0), env);
    rt.on_key = Some(handle_key);
    rt.frame(0.0);

    // Listen on Next, then press Ctrl+Left, which Prev already owns.
    click_key(&mut rt, "kbd-add-next");
    rt.frame(0.0);
    rt.key(ctrl_ev(Key::Left));
    rt.frame(0.0);
    assert!(
        rt.state.shortcuts.is_default(ShortcutAction::Next),
        "a taken key is refused, Next keeps its default"
    );
    assert_eq!(
        rt.state.kbd_conflict.map(|(_, owner)| owner),
        Some(ShortcutAction::Prev),
        "the clash names Prev as the owner"
    );
    assert_eq!(rt.state.kbd_capturing, None);

    // Ctrl+Left still means Prev (never Next).
    rt.key(ctrl_ev(Key::Left));
    rt.frame(0.0);
    let cmds = rt.state.host.recorded_commands();
    assert!(cmds.contains(&Command::Prev) && !cmds.contains(&Command::Next));
}

/// Resetting a rebound shortcut restores its default, through the per-row reset button.
#[test]
fn resetting_a_rebound_shortcut_restores_the_default() {
    use crate::shortcuts::ShortcutAction;
    let _g = config::use_test_config_dir();
    config::save_keybinds(&std::collections::HashMap::new());
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = State::new(PlayerHandle::recording());
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Keyboard;
    let mut rt = Runtime::new(s, view, (1100.0, 900.0), env);
    rt.on_key = Some(handle_key);
    rt.frame(0.0);

    // Rebind Mute to plain J through the pane.
    click_key(&mut rt, "kbd-add-mute");
    rt.frame(0.0);
    rt.key(plain(Key::Text("j".to_string())));
    rt.frame(0.0);
    assert!(!rt.state.shortcuts.is_default(ShortcutAction::Mute));
    // J now mutes too (added alongside the default Ctrl+M).
    rt.key(plain(Key::Text("j".to_string())));
    rt.frame(0.0);
    assert!(
        rt.state
            .host
            .recorded_commands()
            .contains(&Command::ToggleMute)
    );

    // A changed row shows a reset affordance; triggering it (what the button's press
    // calls) restores the default and persists.
    assert!(
        rt.find("kbd-reset-mute").is_some(),
        "a rebound row shows a reset button"
    );
    reset_keybind(&mut rt.state, ShortcutAction::Mute);
    rt.frame(0.0);
    assert!(rt.state.shortcuts.is_default(ShortcutAction::Mute));
    // Ctrl+M mutes again; the reset persisted (a restart reads it as default).
    let base = rt.state.host.recorded_commands().len();
    rt.key(ctrl_ev(Key::Text("m".to_string())));
    rt.frame(0.0);
    assert_eq!(rt.state.host.recorded_commands().len(), base + 1);
    assert_eq!(
        rt.state.host.recorded_commands().last(),
        Some(&Command::ToggleMute)
    );
    assert!(
        State::new(PlayerHandle::offline())
            .shortcuts
            .is_default(ShortcutAction::Mute)
    );
}

/// Navigating away from the Keyboard pane with a row still "listening" drops the
/// capture, so a later keypress elsewhere is never swallowed as a rebind.
#[test]
fn leaving_the_keyboard_pane_cancels_a_pending_capture() {
    use crate::shortcuts::ShortcutAction;
    let _g = config::use_test_config_dir();
    config::save_keybinds(&std::collections::HashMap::new());
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = State::new(PlayerHandle::recording());
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Keyboard;
    let mut rt = Runtime::new(s, view, (1100.0, 900.0), env);
    rt.on_key = Some(handle_key);
    rt.frame(0.0);

    click_key(&mut rt, "kbd-add-play-pause");
    rt.frame(0.0);
    assert_eq!(rt.state.kbd_capturing, Some(ShortcutAction::PlayPause));

    // Switch tabs with the row still armed, then press a key.
    rt.update(|st: &mut State, _tx: &mut rune::Tx| st.settings_tab = SettingsTab::Audio);
    rt.frame(0.0);
    rt.key(plain(Key::Text("x".to_string())));
    rt.frame(0.0);
    assert_eq!(
        rt.state.kbd_capturing, None,
        "the stale capture was dropped"
    );
    assert!(
        rt.state.shortcuts.is_default(ShortcutAction::PlayPause),
        "no accidental rebind happened"
    );
}

/// The Back action (default Escape / Backspace) steps back through `handle_key`: with no
/// overlay open and no text field focused, either key pops the nav stack, just like the
/// title-bar back arrow. Both of Back's default chords are exercised end to end.
#[test]
fn back_keys_step_back_through_handle_key() {
    use crate::shortcuts::ShortcutAction;
    let _g = config::use_test_config_dir();
    config::save_keybinds(&std::collections::HashMap::new());
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = State::new(PlayerHandle::offline());
    // Start on a known page (Home) and drill in to Settings; navigate_to pushes Home onto the
    // back stack. Settings renders without a virtualized grid, so this exercises the Back keys,
    // not page layout.
    s.route = Route::Home;
    navigate_to(&mut s, Route::Settings, None, None, None, None);
    let mut rt = Runtime::new(s, view, (1100.0, 900.0), env);
    rt.on_key = Some(handle_key);
    rt.frame(0.0);

    // Escape steps back to Home.
    rt.key(plain(Key::Escape));
    rt.frame(0.0);
    assert!(
        matches!(rt.state.route, Route::Home),
        "Escape steps back to the previous view"
    );

    // Backspace does too (the second default Back chord).
    rt.update(|st: &mut State, _tx: &mut rune::Tx| {
        navigate_to(st, Route::Settings, None, None, None, None);
    });
    rt.frame(0.0);
    rt.key(plain(Key::Backspace));
    rt.frame(0.0);
    assert!(
        matches!(rt.state.route, Route::Home),
        "Backspace steps back to the previous view"
    );

    // Back is a rebindable action, so it shows in Settings -> Keyboard like the rest.
    assert!(ShortcutAction::ALL.contains(&ShortcutAction::Back));
}

/// Capstone end-to-end: the whole Playlists lifecycle driven through ONE
/// running `Runtime` over the real scanned `testdata/` library, chaining
/// every feature the earlier capstones (above) proved in isolation
/// (create, add from two different surfaces, reorder, rename, custom
/// cover, remove a track), so a cross-feature or state-leak bug has
/// somewhere to hide. The second half is a hard persistence check: a
/// brand-new `Runtime`/`State` (a simulated restart) reads the same
/// playlist back off disk with everything intact, then deletes it.
/// Every step asserts both the rendered UI (`rt.find`/`shows`) and the
/// on-disk `PlaylistStore`, never one alone.
#[test]
fn e2e_playlist_full_lifecycle_journey() {
    use soul_player_host::TrackLocator;

    let _g = config::use_test_config_dir();
    let _ = std::fs::remove_dir_all(playlists::playlist_store_path());
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };

    // ---- 1. Create, via the sidebar nav and the real inline field ----
    let s = populated_state();
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    rt.frame(0.0);

    let track_a = rt.state.library[0].id;
    let track_b = rt.state.library[1].id;
    let track_c = rt.state.library[2].id;
    let loc_a = rt
        .state
        .host
        .locator_of(track_a)
        .expect("a scanned track resolves a durable locator");
    let loc_b = rt.state.host.locator_of(track_b).expect("track b resolves");
    let loc_c = rt.state.host.locator_of(track_c).expect("track c resolves");

    click_key(&mut rt, "nav-playlists");
    assert!(matches!(rt.state.route, Route::Playlists));
    rt.settle_all();
    rt.frame(0.0);

    // The inline New-playlist field lives behind the top bar's "New playlist"
    // button now; reveal it (and settle its drop-in animation) before typing.
    click_key(&mut rt, "playlists-new");
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    click_key(&mut rt, "playlist-new-input");
    rt.ime(rune::Ime::Commit("Summer Mix".to_string()));
    rt.frame(0.0);
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(0.0);

    let pid = rt
        .state
        .open_playlist
        .expect("creating a playlist navigates straight into it");
    assert!(matches!(rt.state.route, Route::Playlist));
    assert_eq!(
        playlists::PlaylistStore::load().get(pid).unwrap().name,
        "Summer Mix",
        "the new playlist persisted to disk"
    );

    rt.settle_all();
    rt.frame(0.0);
    click_key(&mut rt, "detail-back");
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        shows(&rt, "Summer Mix"),
        "the new playlist shows on the Playlists list"
    );
    assert!(rt.find(&format!("playlist-card-{pid}")).is_some());

    // ---- 2. Add from two surfaces ----

    // Surface A: a library track row's context menu. This harness can't
    // drive a real OS right-click popup, so it opens the overlay the same
    // way `views::add_to_playlist`'s own tests do, then drives the real
    // pick row and Done button through the full app `view`.
    click_key(&mut rt, "nav-library");
    for &tid in &[track_a, track_b] {
        rt.update(move |st: &mut State, _tx: &mut Tx| {
            crate::open_add_to_playlist(st, tid);
        });
        rt.settle_all();
        rt.frame(0.0);
        click_key(&mut rt, &format!("add-to-playlist-pick-{pid}"));
        click_key(&mut rt, "add-to-playlist-done");
    }
    assert_eq!(
        playlists::PlaylistStore::load()
            .get(pid)
            .unwrap()
            .entries
            .len(),
        2,
        "both library-surface adds persisted"
    );

    // Surface B: the now-playing heart. Starts a third track "playing"
    // (a fresh insert of the now-playing panel, hence the settle), opens
    // the same membership dialogue from there, and ticks the same
    // playlist.
    rt.update(move |st: &mut State, _tx: &mut Tx| {
        st.now_playing_id = Some(track_c);
    });
    rt.settle_all();
    rt.frame(0.0);
    click_key(&mut rt, "np-heart");
    assert_eq!(rt.state.add_to_playlist_for, vec![track_c]);
    rt.settle_all();
    rt.frame(0.0);
    click_key(&mut rt, &format!("add-to-playlist-pick-{pid}"));
    click_key(&mut rt, "add-to-playlist-done");
    assert_eq!(
        playlists::PlaylistStore::load()
            .get(pid)
            .unwrap()
            .entries
            .len(),
        3,
        "the heart-surface add grew membership to three"
    );

    // ---- 3. Open + verify ----
    click_key(&mut rt, "nav-playlists");
    rt.settle_all();
    rt.frame(0.0);
    click_key(&mut rt, &format!("playlist-card-{pid}"));
    rt.settle_all();
    rt.frame(0.0);
    assert!(rt.find("playlist-row-0").is_some());
    assert!(rt.find("playlist-row-1").is_some());
    assert!(rt.find("playlist-row-2").is_some());
    let entries_before_reorder: Vec<TrackLocator> = rt
        .state
        .playlists
        .get(pid)
        .unwrap()
        .entries
        .iter()
        .map(|e| e.locator.clone())
        .collect();
    assert_eq!(
        entries_before_reorder,
        vec![loc_a.clone(), loc_b.clone(), loc_c.clone()],
        "the three adds landed in the order they happened"
    );

    // ---- 4. Reorder: a drag, then a move button ----
    let (gx, gy0) = rt.find("playlist-grip-0").expect("grip 0 renders");
    let (_, gy2) = rt.find("playlist-grip-2").expect("grip 2 renders");
    rt.pointer_down(gx, gy0);
    rt.pointer_move(gx, gy2);
    rt.frame(0.0);
    rt.pointer_up(gx, gy2);
    rt.frame(0.0);
    let after_drag: Vec<TrackLocator> = rt
        .state
        .playlists
        .get(pid)
        .unwrap()
        .entries
        .iter()
        .map(|e| e.locator.clone())
        .collect();
    assert_eq!(
        after_drag,
        vec![loc_b.clone(), loc_c.clone(), loc_a.clone()],
        "dragging entry 0 onto entry 2 moves it to the end"
    );

    click_key(&mut rt, "playlist-down-0");
    let reordered: Vec<TrackLocator> = playlists::PlaylistStore::load()
        .get(pid)
        .unwrap()
        .entries
        .iter()
        .map(|e| e.locator.clone())
        .collect();
    assert_eq!(
        reordered,
        vec![loc_c, loc_b.clone(), loc_a.clone()],
        "the move-down button swaps the leading pair, and it persists"
    );

    // ---- 5. Rename ----
    click_key(&mut rt, "playlist-rename");
    rt.ime(rune::Ime::Commit("  Festival Favorites  ".to_string()));
    rt.frame(0.0);
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(0.0);
    assert!(
        shows(&rt, "Festival Favorites"),
        "the renamed, trimmed name renders on the detail page"
    );
    assert_eq!(
        playlists::PlaylistStore::load().get(pid).unwrap().name,
        "Festival Favorites",
        "the rename persisted"
    );

    click_key(&mut rt, "detail-back");
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        shows(&rt, "Festival Favorites"),
        "the new name also renders on the Playlists list"
    );
    assert!(
        !shows(&rt, "Summer Mix"),
        "the old name no longer shows anywhere"
    );

    click_key(&mut rt, &format!("playlist-card-{pid}"));
    rt.settle_all();
    rt.frame(0.0);

    // ---- 6. Custom cover: set (pencil -> manage -> Change -> crop ->
    // confirm, the shared album flow), then remove (manage -> delete) ----
    assert!(
        rt.find("playlist-hero-image").is_none(),
        "no custom cover yet"
    );
    click_key(&mut rt, "playlist-edit-artwork");
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    click_key(&mut rt, "artwork-edit-change");
    rt.frame(0.0);
    let (kind, _opts) = rt.file_dialog().expect("Change opens an image file dialog");
    assert_eq!(kind, FileDialogKind::Open);
    rt.resolve_file_dialog(Some(write_temp_real_png())).unwrap();
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    click_key(&mut rt, "artwork-crop-confirm");
    rt.frame(0.0);
    assert!(
        rt.find("playlist-hero-image").is_some(),
        "the hero now renders the custom cover"
    );
    let cover_path = playlists::PlaylistStore::load()
        .custom_cover_path(pid)
        .expect("the confirmed crop persisted as the playlist's custom cover");
    assert!(cover_path.exists(), "the stored cover file exists on disk");

    rt.settle_all();
    rt.frame(0.0);
    click_key(&mut rt, "playlist-edit-artwork");
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    click_key(&mut rt, "artwork-edit-delete");
    rt.frame(0.0);
    assert!(
        rt.find("playlist-hero-image").is_none(),
        "the hero reverts to its default once the cover is removed"
    );
    assert!(
        playlists::PlaylistStore::load()
            .custom_cover_path(pid)
            .is_none(),
        "the store no longer reports a custom cover"
    );
    assert!(!cover_path.exists(), "the cover file is deleted from disk");

    // ---- 7. Remove a track ----
    rt.settle_all();
    rt.frame(0.0);
    click_key(&mut rt, "playlist-remove-0");
    let after_remove: Vec<TrackLocator> = playlists::PlaylistStore::load()
        .get(pid)
        .unwrap()
        .entries
        .iter()
        .map(|e| e.locator.clone())
        .collect();
    assert_eq!(
        after_remove,
        vec![loc_b.clone(), loc_a.clone()],
        "removing entry 0 drops the reordered leader and persists the rest, in order"
    );

    // ---- 8. PERSISTENCE RELOAD: a brand-new Runtime and State, as if
    // the app had restarted, must read everything above straight off
    // disk: name, order, membership, and the removed cover. ----
    let s2 = populated_state();
    let mut rt2 = Runtime::new(s2, view, (1100.0, 720.0), env);
    rt2.frame(0.0);
    rt2.frame(0.0);

    click_key(&mut rt2, "nav-playlists");
    rt2.settle_all();
    rt2.frame(0.0);
    assert!(
        shows(&rt2, "Festival Favorites"),
        "the renamed playlist survived the reload and shows on the list"
    );
    assert!(
        !shows(&rt2, "Summer Mix"),
        "the old name never resurfaces after a reload"
    );
    assert!(
        rt2.find(&format!("playlist-cover-{pid}-custom")).is_none(),
        "the list row's thumbnail does not show the removed cover either"
    );

    click_key(&mut rt2, &format!("playlist-card-{pid}"));
    rt2.settle_all();
    rt2.frame(0.0);
    let reloaded = rt2
        .state
        .playlists
        .get(pid)
        .expect("the playlist reloads from disk");
    assert_eq!(reloaded.name, "Festival Favorites");
    let reloaded_locators: Vec<TrackLocator> =
        reloaded.entries.iter().map(|e| e.locator.clone()).collect();
    assert_eq!(
        reloaded_locators,
        vec![loc_b, loc_a],
        "the reordered, minus-removed track set survived the reload, in order"
    );
    assert!(
        rt2.state.playlists.custom_cover_path(pid).is_none(),
        "the removed cover stayed removed across the reload"
    );
    assert!(
        rt2.find("playlist-hero-image").is_none(),
        "the hero falls back to the mosaic/placeholder, not a stale cover"
    );
    assert!(rt2.find("playlist-row-0").is_some());
    assert!(rt2.find("playlist-row-1").is_some());
    assert!(
        rt2.find("playlist-row-2").is_none(),
        "the removed track never resurfaces"
    );

    // ---- 9. Delete ----
    click_key(&mut rt2, "playlist-delete");
    rt2.settle_all();
    rt2.frame(0.0);
    click_key(&mut rt2, "playlist-delete-confirm");
    assert!(
        matches!(rt2.state.route, Route::Playlists),
        "confirming delete returns to the list"
    );
    assert!(
        rt2.find(&format!("playlist-card-{pid}")).is_none(),
        "the deleted playlist no longer shows on the list"
    );
    assert!(
        playlists::PlaylistStore::load().get(pid).is_none(),
        "the delete persisted: a fresh load no longer has it"
    );
}

/// A Sources refresh clears any stale missing-files notice (the next scan's own
/// `TracksMissing`, applied right after, re-sets it if files vanished).
/// e2e: a playlist track GREYS OUT ("unavailable", not playable) when its
/// source is disabled mid-session, stays in the playlist, and becomes
/// playable again when the source is re-enabled, the universal
/// disabled-state the Sources toggle drives, rendered through the real
/// playlist detail `view`. Complements `playlist_detail`'s static-ghost
/// greying test by exercising the DYNAMIC "lose access to a source" path end
/// to end, and pairs with the host-level
/// `a_local_track_locator_greys_out_when_its_source_is_disabled`.
#[test]
fn e2e_playlist_track_greys_when_its_source_is_disabled_then_returns() {
    let _locale = config::use_test_locale("en");
    let _g = config::use_test_config_dir();
    let _ = std::fs::remove_dir_all(playlists::playlist_store_path());
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };

    // A playlist over two real library tracks.
    let mut s = populated_state();
    let pid = s.playlists.create("Availability");
    let ids: Vec<u32> = s.library.iter().take(2).map(|t| t.id).collect();
    assert_eq!(ids.len(), 2, "the testdata library has at least two tracks");
    for &tid in &ids {
        crate::views::add_to_playlist::add_track_to_playlist(&mut s, tid, pid);
    }
    s.route = Route::Playlist;
    s.open_playlist = Some(pid);

    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);

    // A row is "playable" when it renders as a button (vs the greyed,
    // roleless `unavailable_row`). `playlist_detail`'s own helper is
    // module-private, so inline the same check here.
    let playable = |rt: &Runtime<State>, key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .is_some_and(|e| e.role == "button")
    };

    // Available: both rows are playable.
    assert!(
        playable(&rt, "playlist-row-0"),
        "a track is playable while its source is enabled"
    );
    assert!(playable(&rt, "playlist-row-1"));

    // Lose access: disable the source (the same call the Sources toggle fires).
    scan_in_background(
        &mut rt.state,
        move |h| h.set_folder_enabled(&testdata_dir(), false),
        apply_watch,
        log_scan_error,
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);

    // Greyed: the entries stay in the playlist but are unavailable, not playable.
    assert!(
        !playable(&rt, "playlist-row-0"),
        "a disabled source greys the track (no play affordance)"
    );
    assert!(
        shows(&rt, t!("playlists.unavailable").as_ref()),
        "the greyed row shows the Unavailable label"
    );
    assert_eq!(
        rt.state.playlists.get(pid).unwrap().entries.len(),
        2,
        "greyed entries are NOT dropped from the playlist"
    );

    // Regain access: re-enable the source → playable again.
    scan_in_background(
        &mut rt.state,
        move |h| h.set_folder_enabled(&testdata_dir(), true),
        apply_watch,
        log_scan_error,
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        playable(&rt, "playlist-row-0"),
        "re-enabling the source restores playability"
    );
}

#[test]
fn playback_failed_event_raises_the_matching_notice() {
    let mut s = State::new(PlayerHandle::offline());
    assert_eq!(s.playback_notice, None, "no notice before anything fails");

    s.apply(&Event::PlaybackFailed { unsupported: true });
    assert_eq!(
        s.playback_notice,
        Some(PlaybackNotice::Unsupported),
        "an unsupported-format failure gets the format-specific notice"
    );

    s.apply(&Event::PlaybackFailed { unsupported: false });
    assert_eq!(
        s.playback_notice,
        Some(PlaybackNotice::Failed),
        "another failure gets the generic couldn't-play notice"
    );
}

/// The full render path (not just the pure `active_toasts` derivation): a real re-exported
/// `Event::PlaybackFailed`, applied through the same `State::apply` the event pump drives at
/// runtime, must MOUNT the universal toast card in the overlay, and the card's dismiss must
/// remove it. The backend's `actor_emits_playback_failed_when_the_current_track_cannot_open`
/// proves a real broken open emits this event; the app depends on the host only, so the two
/// halves of the chain live in separate crates.
#[test]
fn a_playback_failed_event_mounts_the_toast_and_dismiss_clears_it() {
    let s = State::new(PlayerHandle::offline());
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1280.0, 900.0), env);
    let mut t = 0.0;
    rt.frame(t);
    assert!(
        rt.presented("toast-playback").is_none(),
        "no playback toast at rest"
    );
    // Both variants mount the card; dismissing clears the notice so it does not linger.
    for unsupported in [true, false] {
        rt.update(move |s: &mut State, _tx: &mut Tx| {
            s.apply(&Event::PlaybackFailed { unsupported });
        });
        t += 1.0;
        rt.frame(t);
        assert!(
            rt.presented("toast-playback").is_some(),
            "a PlaybackFailed event (unsupported={unsupported}) must mount the toast card"
        );
        click_key(&mut rt, "toast-playback-dismiss");
        t += 1.0;
        rt.frame(t);
        assert!(
            rt.presented("toast-playback").is_none(),
            "dismissing must remove the toast (unsupported={unsupported})"
        );
    }
}

#[test]
fn a_playing_tick_retires_the_playback_notice() {
    let mut s = State::new(PlayerHandle::offline());
    s.playback_notice = Some(PlaybackNotice::Unsupported);
    // A Tick showing a track actually playing (e.g. an auto-skip reached a playable
    // track) makes the stale "couldn't play that" banner moot, so it clears.
    s.apply(&Event::Tick(soul_player_host::Tick {
        now_playing_id: Some(1),
        position_secs: 0.0,
        duration_secs: None,
        state: PlayState::Playing,
        shuffle: false,
        repeat: RepeatMode::Off,
        volume: 1.0,
        muted: false,
        analysis_pending: 0,
    }));
    assert_eq!(
        s.playback_notice, None,
        "something is playing now, so the notice is retired"
    );
}

#[test]
fn apply_watch_clears_the_missing_notices() {
    let mut s = populated_state();
    s.missing_notice = Some((PathBuf::from("/music/live"), 3));
    s.found_again_notice = Some((PathBuf::from("/music/live"), 1));
    apply_watch(&mut s, WatchUpdate::default());
    assert_eq!(
        s.missing_notice, None,
        "a Sources refresh clears the stale missing-files notice"
    );
    assert_eq!(s.found_again_notice, None, "and the found-again notice");
}

#[test]
fn a_watch_update_remaps_the_now_playing_id() {
    // The app has no persistent track *selection*; the held TrackIds that must
    // survive a swap are the now-playing id and the OS-media tracker.
    let mut s = populated_state();
    s.now_playing_id = Some(5);
    s.media_last_id = Some(5);
    // A rebake shifted id 5 -> 42 (and would drop 7 as a ghost).
    remap_held_ids(&mut s, |id| match id {
        5 => Some(42),
        7 => None,
        other => Some(other),
    });
    assert_eq!(
        s.now_playing_id,
        Some(42),
        "now-playing follows the song across the swap, not the stale id"
    );
    assert_eq!(
        s.media_last_id,
        Some(42),
        "the media-session tracker follows too"
    );
}

#[test]
fn apply_watch_clears_the_source_limit_notice() {
    let mut s = populated_state();
    // The user hit the source cap trying to add one; then the set changes (e.g. a removal).
    s.source_limit_notice = true;
    apply_watch(&mut s, WatchUpdate::default());
    assert!(
        !s.source_limit_notice,
        "changing the source set retires the 'too many sources' notice"
    );
}

/// A save-failed notice (from `Event::LibraryStateNotSaved`) must SURVIVE the `apply_watch`
/// that completes the same scan (the event lands just before it, setting the pending flag),
/// then clear on the next scan that reports no failure, so its toast reflects the last scan.
#[test]
fn a_save_failure_survives_the_completing_apply_watch_then_clears() {
    let mut s = State::new(PlayerHandle::offline());
    // The event landed before the apply: notice + one-shot pending flag are set.
    s.save_failed_notice = Some(PathBuf::from("/music/live"));
    s.save_failed_pending = true;
    apply_watch(&mut s, WatchUpdate::default());
    assert_eq!(
        s.save_failed_notice.as_deref(),
        Some(std::path::Path::new("/music/live")),
        "the save-failed notice survives the apply that follows its event"
    );
    assert!(
        !s.save_failed_pending,
        "the one-shot pending flag is consumed"
    );
    // A later scan with no failure retires it.
    apply_watch(&mut s, WatchUpdate::default());
    assert!(
        s.save_failed_notice.is_none(),
        "a later clean scan clears the save-failed notice"
    );
}

/// `apply_watch` prunes the unavailable-source toast silences to the sources that are STILL
/// unavailable: a source that recovered (or was removed) drops its silence, so a later
/// outage re-alerts, while a still-missing one stays muted.
#[test]
fn apply_watch_prunes_dismissed_source_toasts_for_recovered_sources() {
    fn local_src(path: &std::path::Path, available: bool) -> soul_player_host::SourceStatus {
        soul_player_host::SourceStatus {
            path: path.to_path_buf(),
            enabled: true,
            available,
            track_count: 0,
            kind: SourceKind::Local {
                path: path.to_path_buf(),
            },
            remote: None,
            index_skew: None,
        }
    }
    let mut s = State::new(PlayerHandle::offline());
    let gone = PathBuf::from("D:\\Gone");
    let back = PathBuf::from("D:\\Back");
    // Both were silenced while unavailable.
    s.source_toast_dismissed
        .insert(gone.to_string_lossy().into_owned());
    s.source_toast_dismissed
        .insert(back.to_string_lossy().into_owned());
    // A scan lands: `back` is available again, `gone` is still unavailable.
    let up = WatchUpdate {
        views: Vec::new(),
        sources: vec![local_src(&gone, false), local_src(&back, true)],
        remap: None,
    };
    apply_watch(&mut s, up);
    assert!(
        s.source_toast_dismissed
            .contains(&gone.to_string_lossy().into_owned()),
        "a still-unavailable dismissed source stays silenced"
    );
    assert!(
        !s.source_toast_dismissed
            .contains(&back.to_string_lossy().into_owned()),
        "a recovered source drops its silence so a future outage re-alerts"
    );
}

/// The missing-files notice renders in Settings → Music Data when set (with the
/// count), and is absent when nothing is missing.
#[test]
fn missing_notice_renders_in_the_sources_page() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::MusicData;
    s.missing_notice = Some((PathBuf::from("/music/Concerts"), 2));
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    // The settings page carries a scrollbar whose live-bound layout needs a waker
    // to settle before the scrolled content is laid out for `find`.
    rt.set_live_waker(std::sync::Arc::new(|| {}));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    // Assert on the COUNT only: other tests mutate the process-global i18n locale
    // in parallel, so the notice may render in any language, but "2" is in every
    // translation. (Also proves it renders: `find` returns the element's text.)
    let notice = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("missing-notice"))
        .and_then(|e| e.text)
        .expect("the missing-files notice renders when set");
    assert!(
        notice.contains('2'),
        "the notice carries the count (any locale): {notice:?}"
    );

    // Absent when nothing is missing.
    let mut s2 = populated_state();
    s2.route = Route::Settings;
    s2.settings_tab = SettingsTab::MusicData;
    s2.missing_notice = None;
    let mut rt2 = Runtime::new(s2, view, (1100.0, 720.0), env);
    rt2.set_live_waker(std::sync::Arc::new(|| {}));
    rt2.frame(0.0);
    rt2.settle_all();
    rt2.frame(0.0);
    assert!(
        rt2.find("missing-notice").is_none(),
        "no notice when nothing is missing"
    );
}

/// The one-time "library identity rebuilt" reassurance notice (host
/// `Event::LibraryIdentityRebuilt`) renders on Settings -> Music Data when set, naming the
/// affected root, and is absent otherwise. The event->state apply is covered elsewhere;
/// this pins the RENDER.
#[test]
fn the_identity_rebuilt_notice_renders_in_the_sources_page() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::MusicData;
    s.identity_rebuilt_notice = Some(PathBuf::from("/music/Live Sets"));
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.set_live_waker(std::sync::Arc::new(|| {}));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    // The interpolated basename is locale-independent, so assert on it (parallel tests
    // mutate the global i18n locale).
    let notice = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("identity-rebuilt-notice"))
        .and_then(|e| e.text)
        .expect("the identity-rebuilt notice renders when set");
    assert!(
        notice.contains("Live Sets"),
        "the notice names the affected root: {notice:?}"
    );

    let mut s2 = populated_state();
    s2.route = Route::Settings;
    s2.settings_tab = SettingsTab::MusicData;
    s2.identity_rebuilt_notice = None;
    let mut rt2 = Runtime::new(s2, view, (1100.0, 720.0), env);
    rt2.set_live_waker(std::sync::Arc::new(|| {}));
    rt2.frame(0.0);
    rt2.settle_all();
    rt2.frame(0.0);
    assert!(
        rt2.find("identity-rebuilt-notice").is_none(),
        "absent when identity was not rebuilt"
    );
}

/// The "source limit reached" notice (set when the user tries to add past `MAX_SOURCES`)
/// renders on Settings -> Music Data when the flag is set, stating the cap, and is absent
/// otherwise. The clear-on-rescan is covered by `apply_watch_clears_the_source_limit_notice`;
/// this pins the RENDER.
#[test]
fn the_source_limit_notice_renders_in_the_sources_page() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::MusicData;
    s.source_limit_notice = true;
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.set_live_waker(std::sync::Arc::new(|| {}));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    let notice = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("source-limit-notice"))
        .and_then(|e| e.text)
        .expect("the source-limit notice renders when the cap is hit");
    assert!(
        notice.contains(&soul_player_host::MAX_SOURCES.to_string()),
        "the notice states the cap (locale-independent number): {notice:?}"
    );

    let mut s2 = populated_state();
    s2.route = Route::Settings;
    s2.settings_tab = SettingsTab::MusicData;
    s2.source_limit_notice = false;
    let mut rt2 = Runtime::new(s2, view, (1100.0, 720.0), env);
    rt2.set_live_waker(std::sync::Arc::new(|| {}));
    rt2.frame(0.0);
    rt2.settle_all();
    rt2.frame(0.0);
    assert!(
        rt2.find("source-limit-notice").is_none(),
        "absent when under the cap"
    );
}

/// A connected remote whose live index version is ahead of the one last synced shows an
/// "update available" cue with a Sync-now button on its row (`remote_update_available`),
/// and a remote synced up to date shows none.
#[test]
fn a_remote_with_a_newer_index_shows_a_sync_now_cue() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let url = "http://up.test:8080";
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::MusicData;
    // Live index version is 3 (from online_remote_status); we last synced at 2.
    s.remote_synced_index.insert(url.to_string(), 2);
    s.sources = vec![online_remote_status(url)];
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(
        rt.find("remote-update-0").is_some(),
        "a remote whose index advanced shows the Sync-now cue"
    );

    // Synced up to date (2 -> 3 would be stale; here synced == live): no cue.
    let mut s2 = settings_state(&[], &[]);
    s2.settings_tab = SettingsTab::MusicData;
    s2.remote_synced_index.insert(url.to_string(), 3);
    s2.sources = vec![online_remote_status(url)];
    let mut rt2 = Runtime::new(s2, view, (1100.0, 720.0), env);
    rt2.frame(0.0);
    assert!(
        rt2.find("remote-update-0").is_none(),
        "a remote synced up to date shows no cue"
    );
}

/// The Missing files card shows the count + Review when something is missing,
/// and is absent on a healthy library.
#[test]
fn missing_files_card_shows_count_and_review_or_hides() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::MusicData;
    s.missing = missing::MissingFilesModel::from_ghosts(scene_missing_ghosts()); // 3 ghosts
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.set_live_waker(std::sync::Arc::new(|| {}));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    let count = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("missing-files-count"))
        .and_then(|e| e.text)
        .expect("the card renders its count");
    assert!(
        count.contains('3'),
        "the card counts the missing tracks (any locale): {count:?}"
    );
    assert!(
        rt.find("missing-files-review").is_some(),
        "the Review button renders"
    );

    // A healthy library (no ghosts): the card is absent.
    let mut s2 = populated_state();
    s2.route = Route::Settings;
    s2.settings_tab = SettingsTab::MusicData;
    let mut rt2 = Runtime::new(s2, view, (1100.0, 720.0), env);
    rt2.set_live_waker(std::sync::Arc::new(|| {}));
    rt2.frame(0.0);
    rt2.settle_all();
    rt2.frame(0.0);
    assert!(
        rt2.find("missing-files").is_none(),
        "no card when nothing is missing"
    );
}

/// The review sub-view lists the album groups + a Locate control when open and
/// populated, and shows its empty state when nothing is missing.
#[test]
fn missing_files_overlay_lists_groups_and_shows_empty_state() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::MusicData;
    s.missing = missing::MissingFilesModel::from_ghosts(scene_missing_ghosts());
    s.settings_missing_open = true;
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.set_live_waker(std::sync::Arc::new(|| {}));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        rt.find("missing-files-card").is_some(),
        "the review modal renders"
    );
    assert!(
        rt.find("missing-group-0").is_some() && rt.find("missing-group-1").is_some(),
        "both album groups render"
    );
    assert!(
        rt.find("missing-locate-0-0").is_some(),
        "a per-row Locate button renders"
    );

    // Open with nothing missing: the empty state, no groups.
    let mut s2 = populated_state();
    s2.route = Route::Settings;
    s2.settings_tab = SettingsTab::MusicData;
    s2.settings_missing_open = true;
    let mut rt2 = Runtime::new(s2, view, (1100.0, 720.0), env);
    rt2.set_live_waker(std::sync::Arc::new(|| {}));
    rt2.frame(0.0);
    rt2.settle_all();
    rt2.frame(0.0);
    assert!(
        rt2.find("missing-files-empty").is_some(),
        "the empty state renders"
    );
    assert!(
        rt2.find("missing-group-0").is_none(),
        "no groups when nothing is missing"
    );
}

/// The clearing in `apply_watch` and the setting from `TracksSkipped` are
/// ordered: the refresh lands FIRST and wipes the previous scan's notice, then
/// this scan's own event re-sets it. Asserted because the two are a hair apart
/// from cancelling each other out, if the clear ever ran last, the notice
/// would be computed, emitted, and then silently thrown away, which is
/// indistinguishable from the bug this whole feature exists to fix.
#[test]
fn a_skip_event_after_the_refresh_survives() {
    let mut s = populated_state();
    let groups = vec![SkippedGroup {
        extension: "aac".into(),
        reason: soul_player_host::SkipReason::DecoderDisabled,
        count: 2,
    }];
    // Previous scan's notice, then this scan's refresh + event, in order.
    s.skip_notice = Some((PathBuf::from("/music/old"), groups.clone()));
    apply_watch(&mut s, WatchUpdate::default());
    s.apply(&Event::TracksSkipped {
        root: PathBuf::from("/music/new"),
        groups: groups.clone(),
    });
    assert_eq!(
        s.skip_notice,
        Some((PathBuf::from("/music/new"), groups)),
        "the notice reflects THIS scan, not the previous one, and is not \
             wiped by the refresh that precedes it"
    );
}

/// The desktop identity must be the Flatpak id inside a Flatpak and the
/// binary name everywhere else.
///
/// This is not cosmetic. Flatpak's D-Bus policy auto-grants exactly one
/// MPRIS name, `org.mpris.MediaPlayer2.$FLATPAK_ID`, so keeping the
/// binary name there means the sandbox refuses the name the app asks for,
/// and media keys plus the desktop's media controls stop seeing the player
/// while the rest of the app carries on looking healthy.
#[test]
fn desktop_identity_follows_the_flatpak_id_when_sandboxed() {
    assert_eq!(
        resolve_desktop_id(Some("co.soulaudio.player")),
        "co.soulaudio.player",
        "inside a Flatpak the id IS the desktop entry's basename"
    );
    assert_eq!(
        resolve_desktop_id(None),
        env!("CARGO_BIN_NAME"),
        "outside, cargo-packager names the entry after the binary"
    );
    // An empty or whitespace-only value is not an identity. Falling through
    // to the binary name beats registering `org.mpris.MediaPlayer2.`, which
    // is not a legal bus name, so the session would fail to publish at all.
    assert_eq!(resolve_desktop_id(Some("")), env!("CARGO_BIN_NAME"));
    assert_eq!(resolve_desktop_id(Some("   ")), env!("CARGO_BIN_NAME"));
}

#[test]
fn apply_watch_clears_the_skip_notice() {
    let mut s = populated_state();
    s.skip_notice = Some((
        PathBuf::from("/music/rips"),
        vec![SkippedGroup {
            extension: "aac".into(),
            reason: soul_player_host::SkipReason::DecoderDisabled,
            count: 4,
        }],
    ));
    apply_watch(&mut s, WatchUpdate::default());
    assert_eq!(
        s.skip_notice, None,
        "a Sources refresh clears the previous scan's skip notice, so a \
             format that is no longer skipped stops being reported"
    );
}

/// The skip report renders in Settings → Music Data with the count, the
/// folder and the offending extension, proving the notice is actually wired
/// into the view, which the formatter's own unit test cannot show.
#[test]
fn skip_notice_renders_in_the_sources_page() {
    // Same locale discipline as `missing_notice_renders_in_the_sources_page`.
    let _guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::MusicData;
    s.skip_notice = Some((
        PathBuf::from("/music/Bootlegs"),
        vec![SkippedGroup {
            extension: "wma".into(),
            reason: soul_player_host::SkipReason::UnsupportedFormat,
            count: 5,
        }],
    ));
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.set_live_waker(std::sync::Arc::new(|| {}));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    // Folder, count and extension appear in every translation (the reason text
    // does not), so this stays locale-independent like the deletion test.
    let notice = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("skip-notice"))
        .and_then(|e| e.text)
        .expect("the skip report renders when set");
    assert!(
        notice.contains("Bootlegs") && notice.contains('5') && notice.contains("wma"),
        "the notice names the folder, the count and the format: {notice:?}"
    );

    // Absent when the scan imported everything it found, a library this build
    // fully decodes must show no notice at all.
    let mut s2 = populated_state();
    s2.route = Route::Settings;
    s2.settings_tab = SettingsTab::MusicData;
    s2.skip_notice = None;
    let mut rt2 = Runtime::new(s2, view, (1100.0, 720.0), env);
    rt2.set_live_waker(std::sync::Arc::new(|| {}));
    rt2.frame(0.0);
    rt2.settle_all();
    rt2.frame(0.0);
    assert!(
        rt2.find("skip-notice").is_none(),
        "nothing was skipped, so no notice"
    );
}

#[test]
fn crash_dialog_shows_only_after_an_unclean_exit() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };

    // A clean start shows no dialog.
    let mut clean = populated_state();
    clean.crashed_last_session = false;
    let mut rt = Runtime::new(clean, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(
        rt.find("crash-dialog").is_none(),
        "no crash dialog on a clean start"
    );

    // After an unclean exit the modal dialog and its report button render.
    let mut crashed = populated_state();
    crashed.crashed_last_session = true;
    let mut rt2 = Runtime::new(crashed, view, (1100.0, 720.0), env);
    rt2.frame(0.0);
    assert!(
        rt2.find("crash-dialog").is_some(),
        "crash dialog shows after an unclean exit"
    );
    assert!(
        rt2.find("crash-report").is_some(),
        "the report button is offered"
    );
}

/// The "Move to Applications" prompt: shown when the app runs from outside
/// Applications, with the disk-image wording there. "Keep Here" on a folder
/// the user picked is remembered, but never for a disk image (which can't
/// be kept), and after a crash the crash report comes first.
#[test]
fn move_to_applications_prompt_offers_and_remembers_keep_here() {
    let _locale = config::use_test_locale("en");
    let _cfg = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let offer = |place| MoveOffer {
        bundle: PathBuf::from("/Users/me/Downloads/Soul Audio Player.app"),
        place,
        error: None,
    };

    let mut rt = Runtime::new(populated_state(), view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(rt.find("move-dialog").is_none(), "installed: no prompt");

    let mut s = populated_state();
    s.move_offer = Some(offer(app_location::Place::DiskImage {
        mount: PathBuf::from("/Volumes/Soul Audio Player"),
    }));
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(rt.find("move-accept").is_some(), "the move is offered");
    assert!(
        rt.find("move-body-dmg").is_some(),
        "the disk image gets its own explanation"
    );
    click_key(&mut rt, "move-keep");
    assert!(rt.find("move-dialog").is_none(), "Keep Here closes it");
    assert_eq!(
        config::load_move_prompt_kept(),
        None,
        "a disk image is never kept for good"
    );

    let mut s = populated_state();
    s.move_offer = Some(offer(app_location::Place::Elsewhere));
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    click_key(&mut rt, "move-keep");
    assert_eq!(
        config::load_move_prompt_kept().as_deref(),
        Some("/Users/me/Downloads/Soul Audio Player.app"),
        "a folder the user picked isn't asked about again"
    );

    let mut s = populated_state();
    s.crashed_last_session = true;
    s.move_offer = Some(offer(app_location::Place::Elsewhere));
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(rt.find("crash-dialog").is_some() && rt.find("move-dialog").is_none());
    click_key(&mut rt, "crash-dismiss");
    assert!(rt.find("move-dialog").is_some(), "then the move prompt");

    let mut s = populated_state();
    s.move_offer = Some(MoveOffer {
        error: Some("Permission denied".into()),
        ..offer(app_location::Place::Elsewhere)
    });
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(rt.find("move-error").is_some(), "a failed move says why");
}

/// The Intel build under Rosetta: a launch prompt to switch (after any
/// crash or move prompt), "Not Now" closes it, and the Updates page keeps
/// offering the switch in its own words, never as a "new version".
#[test]
fn rosetta_prompt_and_updates_page_offer_the_apple_silicon_build() {
    let _locale = config::use_test_locale("en");
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.rosetta_offer = true;
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(rt.find("rosetta-switch").is_some(), "the switch is offered");
    click_key(&mut rt, "rosetta-later");
    assert!(rt.find("rosetta-dialog").is_none(), "Not Now closes it");

    let mut s = populated_state();
    s.rosetta_offer = true;
    s.move_offer = Some(MoveOffer {
        bundle: PathBuf::from("/Users/me/Downloads/Soul Audio Player.app"),
        place: app_location::Place::Elsewhere,
        error: None,
    });
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(
        rt.find("move-dialog").is_some() && rt.find("rosetta-dialog").is_none(),
        "one prompt at a time"
    );

    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::Updates;
    s.update.supported = true;
    scene_settings_updates_native(&mut s);
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(rt.find("install-update").is_some());
    assert_eq!(
        views::settings::update_status_text(&rt.state),
        "The Apple silicon version of Soul Audio Player is available for this Mac."
    );
}

/// Settings → About → Uninstall…: the confirmation lists what goes and
/// says the music stays; Cancel (or Escape) backs out without a trace.
#[test]
fn uninstall_asks_first_and_cancel_backs_out() {
    let _locale = config::use_test_locale("en");
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::About;
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(rt.find("uninstall").is_some(), "About offers the uninstall");
    assert!(rt.find("uninstall-dialog").is_none());
    click_key(&mut rt, "uninstall-open");
    assert!(rt.state.uninstall_confirm);
    for key in ["uninstall-dialog", "uninstall-confirm", "uninstall-cancel"] {
        assert!(rt.find(key).is_some(), "the confirmation shows {key}");
    }
    click_key(&mut rt, "uninstall-cancel");
    assert!(!rt.state.uninstall_confirm && rt.find("uninstall-dialog").is_none());
}

#[test]
fn set_indexing_mode_updates_state_host_and_persists() {
    let _g = config::use_test_config_dir();
    let mut s = populated_state();
    set_indexing_mode(&mut s, IndexingMode::Gentle);
    assert_eq!(
        s.indexing_mode,
        IndexingMode::Gentle,
        "State reflects the choice"
    );
    assert_eq!(
        s.host.indexing_mode(),
        IndexingMode::Gentle,
        "applied to the host for the next scan"
    );
    assert_eq!(config::load_indexing_mode(), "gentle", "persisted");
}

/// The Sources page shows all three indexing-speed buttons (idiot-proof: every
/// option visible) with the current mode selectable.
#[test]
fn indexing_section_renders_the_three_modes_in_sources() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::MusicData;
    s.indexing_mode = IndexingMode::Gentle;
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.set_live_waker(std::sync::Arc::new(|| {}));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        rt.find("indexing-auto").is_some()
            && rt.find("indexing-max").is_some()
            && rt.find("indexing-gentle").is_some(),
        "all three indexing-mode buttons render"
    );
}

#[test]
fn set_loudness_analysis_mode_updates_state_host_and_persists() {
    let _g = config::use_test_config_dir();
    let mut s = populated_state();
    set_loudness_analysis_mode(&mut s, LoudnessAnalysisMode::Off);
    assert_eq!(
        s.loudness_mode,
        LoudnessAnalysisMode::Off,
        "State reflects it"
    );
    assert_eq!(
        s.host.loudness_analysis_mode(),
        LoudnessAnalysisMode::Off,
        "applied to the host (gates the sweep + worker pause)"
    );
    assert_eq!(config::load_loudness_analysis(), "off", "persisted");
}

/// The Sources page shows all three background-loudness-analysis buttons, and clicking
/// one applies the mode through to the state.
#[test]
fn loudness_analysis_section_renders_and_sets_the_mode() {
    let _g = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::MusicData;
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.set_live_waker(std::sync::Arc::new(|| {}));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        rt.find("loudness-off").is_some()
            && rt.find("loudness-throttled").is_some()
            && rt.find("loudness-full").is_some(),
        "all three loudness-analysis buttons render"
    );
    click_key(&mut rt, "loudness-off");
    assert_eq!(
        rt.state.loudness_mode,
        LoudnessAnalysisMode::Off,
        "clicking Off applies the mode"
    );
}

#[test]
fn tick_carries_the_analysis_pending_count() {
    let mut s = State::new(PlayerHandle::offline());
    assert_eq!(s.analysis_pending, 0, "starts with no pending analysis");
    s.apply(&Event::Tick(soul_player_host::Tick {
        now_playing_id: None,
        position_secs: 0.0,
        duration_secs: None,
        state: PlayState::Stopped,
        shuffle: false,
        repeat: RepeatMode::Off,
        volume: 1.0,
        muted: false,
        analysis_pending: 12,
    }));
    assert_eq!(s.analysis_pending, 12, "the tick's count reaches the state");
}

/// The "Analyzing N" line shows in the Settings loudness section while the sweep has work
/// left, and clears once it is caught up.
#[test]
fn analysis_pending_shows_then_clears_the_analyzing_line() {
    let _g = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::MusicData;
    s.analysis_pending = 7;
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.set_live_waker(std::sync::Arc::new(|| {}));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        rt.find("loudness-analyzing").is_some(),
        "the Analyzing line shows while the sweep has work"
    );
    rt.update(|s: &mut State, _tx: &mut Tx| s.analysis_pending = 0);
    rt.frame(0.0);
    assert!(
        rt.find("loudness-analyzing").is_none(),
        "the Analyzing line clears once caught up"
    );
}

/// The now-playing signal-path line renders the formatted chain when a
/// `SignalPath` is present, and is absent when it isn't.
#[test]
fn signal_path_line_renders_in_now_playing() {
    use soul_player_host::{SignalPath, SourceFormat};
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    scene_queue(&mut s); // populates now-playing
    s.signal_path = Some(SignalPath {
        source: SourceFormat::Dsd { rate_hz: 2_822_400 },
        codec: SourceCodec::Dsd,
        decoded_rate: 44_100,
        decoded_bits: 24,
        channels: 2,
        replay_gain_db: 0.0,
        device_rate: 48_000,
        resampling: true,
        output_bits: 24,
        exclusive: false,
        loudness: None,
    });
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(
        rt.find("signal-path").is_some(),
        "the signal-path line renders when a chain is present"
    );
    assert!(
        rt.elements()
            .into_iter()
            .any(|e| e.text.as_deref() == Some("DSD64 · 44.1→48 kHz")),
        "it shows the formatted DSD→resample chain"
    );

    // Absent when there is no signal path.
    let mut s2 = populated_state();
    scene_queue(&mut s2);
    s2.signal_path = None;
    let mut rt2 = Runtime::new(s2, view, (1100.0, 720.0), env);
    rt2.frame(0.0);
    assert!(
        rt2.find("signal-path").is_none(),
        "no signal-path line when there is no chain"
    );
}

/// Settings → Audio shows the signal-path card with the same stage rows
/// (shared `pipeline_rows`), including the not-yet-built "soon" stages.
#[test]
fn signal_path_card_renders_in_settings_audio() {
    use soul_player_host::{SignalPath, SourceFormat};
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    scene_queue(&mut s); // a live chain to read out
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Audio;
    s.signal_path = Some(SignalPath {
        source: SourceFormat::Pcm { bits: 24 },
        codec: SourceCodec::Pcm,
        decoded_rate: 96_000,
        decoded_bits: 24,
        channels: 2,
        replay_gain_db: 0.0,
        device_rate: 96_000,
        resampling: false,
        output_bits: 24,
        exclusive: false,
        loudness: None,
    });
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    // Settings → Audio is laid out AS the pipeline: one card per stage.
    for k in [
        "sp-stage-source",
        "sp-stage-replaygain",
        "sp-stage-resample",
        "sp-stage-dsp",
        "sp-stage-output",
        "sp-stage-exclusive",
    ] {
        assert!(
            rt.find(k).is_some(),
            "stage card {k} renders in the Settings → Audio pipeline"
        );
    }
}

/// The strict (exclusive-or-stop) sub-toggle only appears once exclusive output
/// is on, it's a sub-option of exclusive, so hiding it keeps the card uncluttered
/// for the common (shared) case.
#[test]
fn strict_exclusive_toggle_only_shows_when_exclusive_is_on() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };

    // Exclusive OFF → the Exclusive card renders but no strict sub-toggle.
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Audio;
    s.exclusive = false;
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(rt.find("sp-stage-exclusive").is_some(), "the card renders");
    assert!(
        rt.find("exclusive-strict-toggle").is_none(),
        "no strict toggle when exclusive is off"
    );

    // Exclusive ON → the strict sub-toggle appears.
    let mut s2 = populated_state();
    s2.route = Route::Settings;
    s2.settings_tab = SettingsTab::Audio;
    s2.exclusive = true;
    let mut rt2 = Runtime::new(s2, view, (1100.0, 720.0), env);
    rt2.frame(0.0);
    assert!(
        rt2.find("exclusive-strict-toggle").is_some(),
        "the strict toggle shows once exclusive is on"
    );
}

/// The DSP chain's unit card renders the real graphic-EQ controls, a per-unit
/// enable chip, a preamp, the graph with its nodes, and the Import/Export/Add
/// band controls, all namespaced to the card's position (unit 0 here).
#[test]
fn eq_card_renders_bands_and_enable_in_settings_audio() {
    let _guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Audio;
    // Set the bands explicitly so a sibling test's persisted EQ (e.g. a 1-band
    // import) can't leak in via `populated_state()` and drop `eq-node-0-7`.
    active_eq_mut(&mut s).bands = soul_player_host::default_bands().to_vec();
    // Card 0 open so its body (graph + bands) lays out.
    s.dsp_expanded = vec![true];
    // Tall window so every band row lays out within the scroll content.
    let mut rt = Runtime::new(s, view, (1100.0, 2200.0), env);
    rt.frame(0.0);
    for key in [
        "sp-stage-dsp",
        "dsp-card-0",
        "dsp-en-0",
        "eq-preamp-0",
        "eq-graph-0",
        "eq-node-0-0",
        "eq-node-0-7",
        "eq-import-0",
        "eq-export-0",
        "eq-add-band-0",
    ] {
        assert!(rt.find(key).is_some(), "the EQ card renders {key}");
    }
}

/// Clicking a unit card's enable chip flips that unit's enable.
#[test]
fn toggling_the_eq_enable_flips_state() {
    let _guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Audio;
    // Start from a known-off state (explicit, not the loaded default).
    active_eq_mut(&mut s).enabled = false;
    let mut rt = Runtime::new(s, view, (1100.0, 2200.0), env);
    rt.frame(0.0);
    assert!(
        !active_eq(&rt.state).enabled,
        "the EQ starts off for this test"
    );
    click_key(&mut rt, "dsp-en-0");
    assert!(
        active_eq(&rt.state).enabled,
        "clicking the chip enables the EQ"
    );
}

/// Dragging a band's handle on the graph moves its frequency (x) and gain (y),
/// the end-to-end path through the graph's `on_drag` → `set_eq_band`.
#[test]
fn dragging_a_band_moves_its_frequency_and_gain() {
    let _guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Audio;
    active_eq_mut(&mut s).enabled = true;
    s.dsp_expanded = vec![true];
    let mut rt = Runtime::new(s, view, (1100.0, 2200.0), env);
    rt.frame(0.0);
    let (x, y) = rt.find("eq-graph-0").expect("the EQ graph renders");
    // Press near the centre: grabs the band nearest that frequency.
    rt.pointer_down(x, y);
    rt.frame(0.0);
    let (_, i) = rt.state.eq_selected.expect("pressing selects a band");
    let before = active_eq(&rt.state).bands[i];
    // Drag right (higher frequency) and up (more gain).
    rt.pointer_move(x + 60.0, y - 50.0);
    rt.frame(0.0);
    let after = active_eq(&rt.state).bands[i];
    assert!(
        after.freq > before.freq,
        "drag right raised the frequency ({} -> {})",
        before.freq,
        after.freq
    );
    assert!(
        after.gain_db > before.gain_db,
        "drag up raised the gain ({} -> {})",
        before.gain_db,
        after.gain_db
    );
    rt.pointer_up(x + 60.0, y - 50.0);
    rt.frame(0.0);
    assert_eq!(rt.state.eq_drag, None, "the drag ended");
}

/// Scrolling the wheel over the graph narrows/widens the nearest band's Q, the
/// path through the graph's `on_wheel` → `set_eq_band_q`.
#[test]
fn scrolling_over_the_graph_changes_a_bands_q() {
    let _guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Audio;
    active_eq_mut(&mut s).enabled = true;
    s.dsp_expanded = vec![true];
    s.dsp_active = Some(0); // arm the card so its graph takes the wheel
    let mut rt = Runtime::new(s, view, (1100.0, 2200.0), env);
    rt.frame(0.0);
    let (x, y) = rt.find("eq-graph-0").expect("the EQ graph renders");
    // Scroll up → narrower (higher Q) on the nearest band (default Q 1.0).
    rt.wheel_event(WheelEvent::new(0.0, -10.0).at(x, y));
    rt.frame(0.0);
    let (_, i) = rt
        .state
        .eq_selected
        .expect("the wheel selects the nearest band");
    let q_up = active_eq(&rt.state).bands[i].q;
    assert!(q_up > 1.0, "scroll up narrowed the band (Q {q_up} > 1.0)");
    // Two notches down → wider again.
    rt.wheel_event(WheelEvent::new(0.0, 10.0).at(x, y));
    rt.wheel_event(WheelEvent::new(0.0, 10.0).at(x, y));
    rt.frame(0.0);
    assert!(
        active_eq(&rt.state).bands[i].q < q_up,
        "scroll down widened it again ({} < {q_up})",
        active_eq(&rt.state).bands[i].q
    );
}

/// Clicking anywhere outside an armed DSP card disarms it, so scrolling the settings
/// page past the EQ stops nudging bands; clicking inside (its graph) keeps it armed for
/// editing. This is the `on_any_press` dismiss-and-propagate hook wired onto the card.
#[test]
fn clicking_outside_the_armed_dsp_card_disarms_it() {
    let _guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Audio;
    active_eq_mut(&mut s).enabled = true;
    s.dsp_expanded = vec![true];
    s.dsp_active = Some(0); // armed
    let mut rt = Runtime::new(s, view, (1100.0, 2200.0), env);
    rt.frame(0.0);
    assert_eq!(
        rt.state.dsp_active,
        Some(0),
        "precondition: the card is armed"
    );
    // A press inside the card (on its graph) keeps it armed, so you can keep editing.
    let (gx, gy) = rt.find("eq-graph-0").expect("the EQ graph renders");
    rt.pointer_down(gx, gy);
    rt.pointer_up(gx, gy);
    rt.frame(0.0);
    assert_eq!(
        rt.state.dsp_active,
        Some(0),
        "a press inside the card keeps it armed"
    );
    // A press out in the left sidebar (empty space, well outside the card) disarms it.
    rt.pointer_down(80.0, 700.0);
    rt.pointer_up(80.0, 700.0);
    rt.frame(0.0);
    assert_eq!(
        rt.state.dsp_active, None,
        "a press outside the card disarms it"
    );
}

/// The expandable editor adds and removes bands and cycles a band's shape.
#[test]
fn the_band_editor_adds_removes_and_edits_bands() {
    let _guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Audio;
    active_eq_mut(&mut s).enabled = true;
    active_eq_mut(&mut s).bands = soul_player_host::default_bands().to_vec();
    s.dsp_expanded = vec![true];
    let mut rt = Runtime::new(s, view, (1100.0, 2600.0), env);
    rt.frame(0.0);
    let n0 = active_eq(&rt.state).bands.len();
    // Add a band.
    click_key(&mut rt, "eq-add-band-0");
    rt.frame(0.0);
    assert_eq!(
        active_eq(&rt.state).bands.len(),
        n0 + 1,
        "Add band appends a band"
    );
    // Cycle band 1's shape.
    let k0 = active_eq(&rt.state).bands[1].kind;
    click_key(&mut rt, "eq-band-type-0-1");
    rt.frame(0.0);
    assert_ne!(
        active_eq(&rt.state).bands[1].kind,
        k0,
        "the type chip cycles the shape"
    );
    // Remove band 0.
    click_key(&mut rt, "eq-band-rm-0-0");
    rt.frame(0.0);
    assert_eq!(active_eq(&rt.state).bands.len(), n0, "remove drops a band");
}

/// EQ auto-headroom: a boosting unit's combined response is pulled back to <= 0 dBFS by
/// folding -(peak) into the preamp pushed to the sink (the transparent foobar2000 /
/// AutoEQ / Roon default), while a disabled unit is left untouched.
#[test]
fn eq_auto_headroom_pulls_a_boost_under_full_scale() {
    use crate::state_ops::{chain_with_headroom, eq_headroom_db};
    use soul_player_host::{Band, DspUnit, EqUnit, default_bands};
    let mut band: Band = default_bands()[0];
    band.kind = BandKind::Peaking;
    band.freq = 1000.0;
    band.gain_db = 12.0;
    band.q = 1.0;
    band.enabled = true;
    let eq = EqUnit {
        enabled: true,
        preamp_db: 3.0,
        bands: vec![band],
        ..EqUnit::default()
    };

    // Before: a +12 dB bell plus a +3 dB preamp needs real headroom (> 6 dB).
    let need = eq_headroom_db(&eq.bands, eq.preamp_db);
    assert!(
        need < -6.0,
        "a hot EQ needs more than 6 dB of headroom (got {need})"
    );

    let out = chain_with_headroom(&[DspUnit::Eq(eq.clone())]);
    let folded = out[0].as_eq().expect("expected an EQ unit back");
    // After folding, the pushed unit needs ~no further headroom: it peaks at ~0 dBFS.
    let residual = eq_headroom_db(&folded.bands, folded.preamp_db);
    assert!(
        residual >= -0.2,
        "auto-headroom lands the peak at ~0 dBFS (residual {residual})"
    );
    assert!(
        folded.preamp_db < eq.preamp_db,
        "the pushed preamp is attenuated"
    );

    // A disabled unit is a passthrough and is left untouched.
    let mut off = eq;
    off.enabled = false;
    let out = chain_with_headroom(&[DspUnit::Eq(off.clone())]);
    let u = out[0].as_eq().unwrap();
    assert_eq!(u.preamp_db, off.preamp_db, "a disabled unit is left alone");
}

/// Regression: boosting ALL bands needs more than the ±12 dB preamp clamp of headroom.
/// The folded auto-headroom must survive the host's `sanitize_chain` (which used to clamp
/// the preamp to -12 dB, re-introducing the clipping the headroom was meant to remove).
#[test]
fn eq_auto_headroom_covers_a_fully_boosted_chain_past_the_old_preamp_clamp() {
    use crate::state_ops::{chain_with_headroom, eq_headroom_db};
    use soul_player_host::{DspUnit, EqUnit, PlayerHandle, default_bands};
    // Every default band boosted to the +12 dB max: the combined peak far exceeds 12 dB.
    let mut bands = default_bands().to_vec();
    for b in &mut bands {
        b.kind = BandKind::Peaking;
        b.gain_db = 12.0;
        b.enabled = true;
    }
    let eq = EqUnit {
        enabled: true,
        preamp_db: 0.0,
        bands,
        ..EqUnit::default()
    };
    let need = eq_headroom_db(&eq.bands, eq.preamp_db);
    assert!(
        need < -12.0,
        "a fully-boosted chain needs more than the old ±12 dB clamp (got {need})"
    );

    // Push the auto-headroom'd chain through the host, which sanitizes it, then read back.
    let host = PlayerHandle::offline();
    host.set_dsp_chain(chain_with_headroom(&[DspUnit::Eq(eq)]));
    let live = host.dsp_chain();
    let u = live.units[0].as_eq().expect("an EQ unit is live");
    let residual = eq_headroom_db(&u.bands, u.preamp_db);
    assert!(
        residual >= -0.5,
        "the sanitized live chain still clips by {residual} dB (the preamp clamp defeated the headroom)"
    );
}

/// Right-clicking a band's type chip opens a shape dropdown; picking a shape sets the
/// band to exactly that shape (unlike the left-click, which only cycles to the next).
#[test]
fn eq_band_type_dropdown_picks_a_specific_shape() {
    let _guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Audio;
    active_eq_mut(&mut s).enabled = true;
    active_eq_mut(&mut s).bands = soul_player_host::default_bands().to_vec();
    // Start band 0 as a low shelf so picking a high shelf is a real change.
    active_eq_mut(&mut s).bands[0].kind = BandKind::LowShelf;
    s.dsp_expanded = vec![true];
    let mut rt = Runtime::new(s, view, (1100.0, 2600.0), env);
    rt.frame(0.0);
    // Right-click band 0's type chip = open its shape dropdown (what on_secondary_press does).
    crate::toggle_dropdown(&mut rt.state, "eq-band-type-0-0");
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        rt.find("eq-band-type-0-0-menu").is_some(),
        "the shape dropdown opens"
    );
    // Pick "Hi shelf" directly from the dropdown.
    click_key(&mut rt, "eq-band-type-0-0-opt-highshelf");
    rt.frame(0.0);
    assert_eq!(
        active_eq(&rt.state).bands[0].kind,
        BandKind::HighShelf,
        "picking a shape sets the band to exactly that shape"
    );
    assert!(
        rt.state.open_dropdown.is_none(),
        "picking a shape closes the dropdown"
    );
}

/// The band-table numbers are Ableton-style number boxes: unit-test the gesture
/// mutators directly, a vertical drag applies absolutely from the press value
/// (up raises it), the wheel nudges it one notch, and gain/freq/Q each use their
/// own scale (linear dB, geometric Hz, geometric Q).
#[test]
fn band_table_number_gestures_change_the_value() {
    let _guard = config::use_test_config_dir();
    let mut s = populated_state();
    active_eq_mut(&mut s).bands = soul_player_host::default_bands().to_vec();
    // Gain drag: start at band 1's gain; dragging up (negative dy) raises it,
    // and the result is measured from the press value, not accumulated.
    let g0 = active_eq(&s).bands[1].gain_db;
    eq_num_drag_start(&mut s, 0, 1, NumField::Gain);
    eq_num_drag_move(&mut s, -30.0); // 30 pt up ≈ +3.0 dB
    let g_up = active_eq(&s).bands[1].gain_db;
    assert!(g_up > g0, "drag up raised gain ({g0} -> {g_up})");
    eq_num_drag_move(&mut s, 0.0); // back to the press point
    assert!(
        (active_eq(&s).bands[1].gain_db - g0).abs() < 0.05,
        "drag is absolute from the press value, not cumulative"
    );
    eq_num_drag_end(&mut s);
    assert_eq!(s.eq_num_drag, None, "the drag ended");
    // Frequency drag is geometric: dragging up raises Hz.
    let f0 = active_eq(&s).bands[2].freq;
    eq_num_drag_start(&mut s, 0, 2, NumField::Freq);
    eq_num_drag_move(&mut s, -FREQ_DRAG_PX_PER_OCTAVE); // one octave up
    assert!(
        (active_eq(&s).bands[2].freq / f0 - 2.0).abs() < 0.05,
        "one octave of drag doubled the frequency ({f0} -> {})",
        active_eq(&s).bands[2].freq
    );
    eq_num_drag_end(&mut s);
    // Wheel: up widens/raises; here Q up = narrower (higher Q).
    let q0 = active_eq(&s).bands[0].q;
    eq_num_scroll(&mut s, 0, 0, NumField::Q, true, false);
    assert!(active_eq(&s).bands[0].q > q0, "scroll up raised Q");
    eq_num_scroll(&mut s, 0, 0, NumField::Q, false, false);
    eq_num_scroll(&mut s, 0, 0, NumField::Q, false, false);
    assert!(
        active_eq(&s).bands[0].q < q0,
        "two notches down lowered it below start"
    );
}

/// Holding Shift while scrolling a band number makes a finer step than a plain
/// notch, the DAW fine-adjust gesture (the wheel handler passes `ev.mods.shift`).
#[test]
fn shift_scroll_fine_tunes_a_band_number() {
    let _guard = config::use_test_config_dir();
    let mut s = populated_state();
    active_eq_mut(&mut s).bands = soul_player_host::default_bands().to_vec();
    let g0 = active_eq(&s).bands[0].gain_db;
    // One coarse notch up.
    eq_num_scroll(&mut s, 0, 0, NumField::Gain, true, false);
    let coarse = active_eq(&s).bands[0].gain_db - g0;
    // Reset, then one Shift (fine) notch up.
    set_eq_band_gain(&mut s, 0, 0, g0);
    eq_num_scroll(&mut s, 0, 0, NumField::Gain, true, true);
    let fine = active_eq(&s).bands[0].gain_db - g0;
    assert!(
        fine > 0.0 && fine < coarse,
        "Shift makes a finer gain step (fine {fine} < coarse {coarse})"
    );
}

/// Regression: scrolling a band number must step in BOTH directions, a notched
/// wheel up raises it and down lowers it (the bug had both directions lowering).
/// Drives the real `on_wheel` handler through the harness.
#[test]
fn number_box_wheel_steps_both_directions() {
    let _guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Audio;
    active_eq_mut(&mut s).enabled = true;
    active_eq_mut(&mut s).bands = soul_player_host::default_bands().to_vec();
    s.dsp_expanded = vec![true];
    s.dsp_active = Some(0); // arm the card so its number boxes take the wheel
    let mut rt = Runtime::new(s, view, (1100.0, 2600.0), env);
    rt.frame(0.0);
    let (x, y) = rt
        .find("eq-num-freq-0-0")
        .expect("band 0's freq box renders");
    let f0 = active_eq(&rt.state).bands[0].freq;
    rt.wheel_event(WheelEvent::new(0.0, -10.0).at(x, y)); // up
    rt.frame(0.0);
    let up = active_eq(&rt.state).bands[0].freq;
    assert!(up > f0, "scroll up raised the frequency ({f0} -> {up})");
    rt.wheel_event(WheelEvent::new(0.0, 10.0).at(x, y)); // down
    rt.wheel_event(WheelEvent::new(0.0, 10.0).at(x, y));
    rt.frame(0.0);
    assert!(
        active_eq(&rt.state).bands[0].freq < up,
        "scroll down lowered it again ({up} -> {})",
        active_eq(&rt.state).bands[0].freq
    );
}

/// A trackpad's fine `precise` wheel deltas accumulate into discrete steps and
/// still reverse direction (the one-direction bug was worst on precise devices).
#[test]
fn number_box_trackpad_wheel_accumulates_and_reverses() {
    let _guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Audio;
    active_eq_mut(&mut s).enabled = true;
    active_eq_mut(&mut s).bands = soul_player_host::default_bands().to_vec();
    s.dsp_expanded = vec![true];
    s.dsp_active = Some(0); // arm the card so its number boxes take the wheel
    let mut rt = Runtime::new(s, view, (1100.0, 2600.0), env);
    rt.frame(0.0);
    let (x, y) = rt
        .find("eq-num-freq-0-0")
        .expect("band 0's freq box renders");
    let f0 = active_eq(&rt.state).bands[0].freq;
    // Several small upward precise deltas sum past a notch → at least one step up.
    for _ in 0..4 {
        rt.wheel_event(WheelEvent::new(0.0, -8.0).at(x, y).precise(true));
    }
    rt.frame(0.0);
    let up = active_eq(&rt.state).bands[0].freq;
    assert!(
        up > f0,
        "precise scroll up raised the frequency ({f0} -> {up})"
    );
    for _ in 0..4 {
        rt.wheel_event(WheelEvent::new(0.0, 8.0).at(x, y).precise(true));
    }
    rt.frame(0.0);
    assert!(
        active_eq(&rt.state).bands[0].freq < up,
        "precise scroll down reversed it ({up} -> {})",
        active_eq(&rt.state).bands[0].freq
    );
}

/// Windows turns Shift+wheel into a HORIZONTAL wheel: the delta arrives in `dx`
/// with `dy == 0`. The number box must still step (the "Shift+scroll does
/// nothing" bug), with the same direction convention as the vertical wheel.
#[test]
fn number_box_horizontal_wheel_steps_like_vertical() {
    let _guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Audio;
    active_eq_mut(&mut s).enabled = true;
    active_eq_mut(&mut s).bands = soul_player_host::default_bands().to_vec();
    s.dsp_expanded = vec![true];
    s.dsp_active = Some(0); // arm the card so its number boxes take the wheel
    let mut rt = Runtime::new(s, view, (1100.0, 2600.0), env);
    rt.frame(0.0);
    let (x, y) = rt
        .find("eq-num-freq-0-0")
        .expect("band 0's freq box renders");
    let f0 = active_eq(&rt.state).bands[0].freq;
    // dx < 0 (horizontal "up") raises, mirroring dy < 0.
    rt.wheel_event(WheelEvent::new(-40.0, 0.0).at(x, y));
    rt.frame(0.0);
    let up = active_eq(&rt.state).bands[0].freq;
    assert!(
        up > f0,
        "horizontal (dx) scroll up raised freq ({f0} -> {up})"
    );
    rt.wheel_event(WheelEvent::new(40.0, 0.0).at(x, y));
    rt.wheel_event(WheelEvent::new(40.0, 0.0).at(x, y));
    rt.frame(0.0);
    assert!(
        active_eq(&rt.state).bands[0].freq < up,
        "horizontal (dx) scroll down lowered it ({up} -> {})",
        active_eq(&rt.state).bands[0].freq
    );
}

/// Holding Shift while dragging a band number fine-tunes it, the same drag
/// travel changes the value less (the drag reads `State::shift_held`, which the
/// key handler keeps current).
#[test]
fn shift_drag_fine_tunes_a_band_number() {
    let _guard = config::use_test_config_dir();
    let mut s = populated_state();
    active_eq_mut(&mut s).bands = soul_player_host::default_bands().to_vec();
    let g0 = active_eq(&s).bands[1].gain_db;
    // Plain drag up by 20 points.
    eq_num_drag_start(&mut s, 0, 1, NumField::Gain);
    eq_num_drag_move(&mut s, -20.0);
    let coarse = active_eq(&s).bands[1].gain_db - g0;
    eq_num_drag_end(&mut s);
    // Same drag with Shift held, a finer change.
    set_eq_band_gain(&mut s, 0, 1, g0);
    s.shift_held = true;
    eq_num_drag_start(&mut s, 0, 1, NumField::Gain);
    eq_num_drag_move(&mut s, -20.0);
    let fine = active_eq(&s).bands[1].gain_db - g0;
    assert!(
        fine > 0.0 && fine < coarse,
        "Shift+drag is finer (fine {fine} < coarse {coarse})"
    );
}

/// Double-clicking a band number opens an inline text field; typing a value and
/// committing applies it. Drives the real widget through the harness (double
/// press → IME commit → Return).
#[test]
fn double_clicking_a_band_number_types_a_new_value() {
    let _guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Audio;
    active_eq_mut(&mut s).enabled = true;
    active_eq_mut(&mut s).bands = soul_player_host::default_bands().to_vec();
    s.dsp_expanded = vec![true];
    let mut rt = Runtime::new(s, view, (1100.0, 2600.0), env);
    rt.frame(0.0);
    let (x, y) = rt
        .find("eq-num-freq-0-1")
        .expect("band 1's freq number renders");
    // Double-click the frequency to open the editor.
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert!(
        rt.state.eq_edit.is_some(),
        "double-click opens the inline editor"
    );
    // Type a new frequency and commit with Return.
    rt.ime(rune::Ime::Commit("5000".into()));
    rt.frame(0.0);
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(0.0);
    assert!(rt.state.eq_edit.is_none(), "Return closes the editor");
    assert!(
        (active_eq(&rt.state).bands[1].freq - 5000.0).abs() < 1.0,
        "the typed frequency applied (got {})",
        active_eq(&rt.state).bands[1].freq
    );
}

/// A non-finite inline EQ entry ("nan"/"inf") is REJECTED, not written to the
/// band. `f32::clamp` passes NaN through, so without an explicit finite check a
/// typed "nan" would reach the real-time biquad and make it output NaN forever
/// (the filter's feedback state never recovers, and the bad value persists to the
/// saved profile). The band keeps its prior, finite value instead.
#[test]
fn eq_rejects_a_non_finite_inline_entry() {
    let _guard = config::use_test_config_dir();
    let mut s = populated_state();
    active_eq_mut(&mut s).enabled = true;
    active_eq_mut(&mut s).bands = soul_player_host::default_bands().to_vec();
    let before = active_eq(&s).bands[1].freq;
    assert!(before.is_finite(), "the band starts finite");

    // Open band 1's frequency editor and type "nan", then commit.
    eq_edit_start(&mut s, 0, 1, NumField::Freq);
    s.eq_edit_buf = rune::TextEdit::new("nan");
    commit_eq_edit(&mut s);

    let after = active_eq(&s).bands[1].freq;
    assert_eq!(
        after, before,
        "a non-finite entry leaves the band unchanged"
    );
    assert!(after.is_finite(), "the band frequency stays finite");
}

/// Double-clicking a DSP card's title opens an inline rename field; typing a name
/// and committing applies it to the unit (and clears the rename marker). Drives the
/// real widget through the harness (double press → IME commit → Return), mirroring
/// `double_clicking_a_band_number_types_a_new_value`.
#[test]
fn double_clicking_a_dsp_title_renames_the_unit() {
    let _guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Audio;
    s.dsp_units = vec![DspUnit::Eq(EqUnit::default())];
    s.dsp_expanded = vec![true];
    let mut rt = Runtime::new(s, view, (1100.0, 2600.0), env);
    rt.frame(0.0);
    let (x, y) = rt.find("dsp-name-0").expect("the unit title renders");
    // Double-click the title to open the rename editor.
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert_eq!(
        rt.state.dsp_rename,
        Some(0),
        "double-click opens the inline rename editor"
    );
    // Type a name and commit with Return.
    rt.ime(rune::Ime::Commit("my-name".into()));
    rt.frame(0.0);
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(0.0);
    assert_eq!(rt.state.dsp_rename, None, "Return closes the rename editor");
    assert_eq!(
        rt.state.dsp_units[0].name(),
        Some("my-name"),
        "the typed name applied to the unit (got {:?})",
        rt.state.dsp_units[0].name()
    );
}

/// The unit title reads "<name> (EQ)" when the unit is named, and just "EQ" when it
/// isn't, the rename feature's read side.
#[test]
fn a_named_unit_shows_its_name_beside_the_type() {
    let _guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let label_for = |name: Option<&str>| {
        let mut s = populated_state();
        s.route = Route::Settings;
        s.settings_tab = SettingsTab::Audio;
        s.dsp_units = vec![DspUnit::Eq(EqUnit {
            name: name.map(String::from),
            ..EqUnit::default()
        })];
        // Collapse the card so the whole stage lays out within the window.
        s.dsp_expanded = vec![false];
        let mut rt = Runtime::new(s, view, (1100.0, 2600.0), env);
        rt.frame(0.0);
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("dsp-name-0"))
            .and_then(|e| e.text)
            .expect("the unit title renders")
    };
    assert_eq!(label_for(Some("my-name")), "my-name (EQ)");
    assert_eq!(label_for(None), "EQ");
}

/// Opening the "+ Add DSP" dropdown while scrolled down must NOT jump the page
/// to the top (the reported bug): the dropdown anchors to the button where it is.
#[test]
fn opening_add_dsp_does_not_scroll_the_page() {
    let _guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Audio;
    // A tall chain (first card expanded) so the content overflows a short window
    // and the Add control sits well below the fold.
    let bands = soul_player_host::default_bands().to_vec();
    s.dsp_units = vec![
        DspUnit::Eq(EqUnit {
            bands,
            ..EqUnit::default()
        }),
        DspUnit::Eq(EqUnit::default()),
        DspUnit::Eq(EqUnit::default()),
    ];
    s.dsp_expanded = vec![true, false, false];
    let mut rt = Runtime::new(s, view, (1300.0, 640.0), env);
    rt.frame(0.0);
    // Scroll down until the Add control is in view.
    for _ in 0..30 {
        rt.wheel(900.0, 400.0, -120.0);
    }
    rt.frame(0.0);
    let (ax, ay) = rt
        .find("dsp-add")
        .expect("Add DSP is in view after scrolling");
    // Click it, then check the Add control stays roughly where it was (the page
    // did not jump to the top, which would shove the control far off-screen).
    rt.pointer_down(ax, ay);
    rt.pointer_up(ax, ay);
    rt.settle_all();
    rt.frame(0.0);
    assert_eq!(
        rt.state.open_dropdown.as_deref(),
        Some("dsp-add"),
        "the dropdown opened"
    );
    let add_after = rt.find("dsp-add").map(|(_, y)| y);
    assert!(
        add_after.is_some_and(|y| (y - ay).abs() < 60.0),
        "the Add control stayed put (was {ay}, now {add_after:?}), the page did not jump"
    );
}

/// "+ Add DSP" opens the themed type dropdown, EQ selectable plus a disabled
/// "coming soon" teaser row; picking EQ appends a unit and opens its card.
#[test]
fn add_dsp_menu_offers_eq_and_a_coming_soon_row() {
    let _guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Audio;
    s.dsp_units = vec![DspUnit::Eq(EqUnit::default())];
    s.dsp_expanded = vec![false];
    let mut rt = Runtime::new(s, view, (1500.0, 2200.0), env);
    rt.frame(0.0);
    // Open the dropdown, settle its enter animation.
    click_key(&mut rt, "dsp-add");
    rt.settle_all();
    rt.frame(0.0);
    assert_eq!(rt.state.open_dropdown.as_deref(), Some("dsp-add"));
    assert!(rt.find("dsp-add-opt-eq").is_some(), "EQ is listed");
    assert!(
        rt.find("dsp-add-opt-soon").is_some(),
        "a 'more DSP coming soon' teaser row is shown"
    );
    // Pick EQ → appends a unit + opens its card + closes the menu.
    click_key(&mut rt, "dsp-add-opt-eq");
    rt.frame(0.0);
    assert_eq!(rt.state.dsp_units.len(), 2, "picking EQ appends a unit");
    assert_eq!(rt.state.open_dropdown, None, "picking closes the menu");
    assert_eq!(
        rt.state.dsp_expanded,
        vec![false, true],
        "the appended card opens, the existing one is untouched"
    );
}

/// The reorder drop line marks the correct GAP for the drag direction: dragging
/// the top card down to the bottom shows the line BELOW the last card (not above
/// it), and dragging the bottom card up shows it ABOVE the first.
#[test]
fn the_drop_line_follows_the_drag_direction() {
    let _guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let drag_scene = |drag: (usize, usize)| {
        let mut s = populated_state();
        s.route = Route::Settings;
        s.settings_tab = SettingsTab::Audio;
        s.dsp_units = vec![
            DspUnit::Eq(EqUnit::default()),
            DspUnit::Eq(EqUnit::default()),
            DspUnit::Eq(EqUnit::default()),
        ];
        s.dsp_expanded = vec![false, false, false];
        s.dsp_drag = Some(drag);
        let mut rt = Runtime::new(s, view, (1500.0, 2600.0), env);
        rt.frame(0.0);
        let (_, drop) = rt.find("dsp-drop").expect("the drop line renders");
        let (_, first) = rt.find("dsp-card-0").expect("the first card renders");
        let (_, last) = rt.find("dsp-card-2").expect("the last card renders");
        (drop, first, last)
    };
    // Dragging card 0 down onto slot 2 → the line lands below the last card.
    let (drop_down, _, last_card) = drag_scene((0, 2));
    assert!(
        drop_down > last_card,
        "dragging down, the line is below the last card ({drop_down} > {last_card})"
    );
    // Dragging card 2 up onto slot 0 → the line lands above the first card.
    let (drop_up, first_card, _) = drag_scene((2, 0));
    assert!(
        drop_up < first_card,
        "dragging up, the line is above the first card ({drop_up} < {first_card})"
    );
}

/// Per-card chips + grip: a card's enable chip toggles only its unit, the grip
/// reorders the chain (carrying the expand flag), and the remove chip drops it.
#[test]
fn per_card_toggle_remove_and_reorder() {
    let _guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Audio;
    // Three collapsed units so every header (and its chips/grip) lays out.
    s.dsp_units = vec![
        DspUnit::Eq(EqUnit::default()),
        DspUnit::Eq(EqUnit::default()),
        DspUnit::Eq(EqUnit::default()),
    ];
    set_dsp_unit_enabled(&mut s, 0, true);
    set_dsp_unit_enabled(&mut s, 1, true);
    set_dsp_unit_enabled(&mut s, 2, true);
    // Distinct expand flags so the reorder's flag-tracking is observable.
    s.dsp_expanded = vec![true, false, false];
    let mut rt = Runtime::new(s, view, (1500.0, 2600.0), env);
    rt.frame(0.0);
    // Enable chip toggles ONLY unit 1.
    click_key(&mut rt, "dsp-en-1");
    rt.frame(0.0);
    assert!(!rt.state.dsp_units[1].enabled(), "the chip disabled unit 1");
    assert!(rt.state.dsp_units[0].enabled(), "unit 0 untouched");
    assert!(rt.state.dsp_units[2].enabled(), "unit 2 untouched");
    // Grip-drag unit 0 ONTO unit 1's row → it reorders to index 1, its open flag
    // riding along. The drop target is whichever card the pointer is over (exact,
    // height-agnostic), resolved by `element_at`, so settle a frame after the move
    // for the pick to land before releasing.
    let (gx, gy0) = rt.find("dsp-grip-0").expect("unit 0's grip renders");
    let (_, gy1) = rt.find("dsp-grip-1").expect("unit 1's grip renders");
    rt.pointer_down(gx, gy0);
    rt.pointer_move(gx, gy1);
    rt.frame(0.0);
    rt.pointer_up(gx, gy1);
    rt.frame(0.0);
    assert_eq!(
        rt.state.dsp_expanded,
        vec![false, true, false],
        "the dragged card's open flag moved with it to index 1"
    );
    // Remove chip drops its unit.
    let n = rt.state.dsp_units.len();
    click_key(&mut rt, "dsp-rm-2");
    rt.frame(0.0);
    assert_eq!(rt.state.dsp_units.len(), n - 1, "the chip removed a unit");
    assert_eq!(
        rt.state.dsp_expanded.len(),
        n - 1,
        "the expand flags stay parallel to the units"
    );
}

/// DSP profiles: editing auto-saves into the active profile; new/switch/duplicate/
/// delete manage the set; the live chain follows the active profile; the last profile
/// can't be deleted; and editing one profile leaves the others untouched.
#[test]
fn profile_mutators_switch_create_duplicate_delete_and_autosave() {
    let _g = config::use_test_config_dir();
    let mut s = State::new(PlayerHandle::offline());
    // Set a known starting state explicitly (per the config-test convention).
    s.profile_set = ProfileSet::new(
        vec![Profile::new(
            "Default",
            DspChain::new(vec![DspUnit::Eq(EqUnit::default())]),
        )],
        0,
    );
    s.dsp_units = s.profile_set.active_chain().unwrap().units.clone();

    // Editing the live chain auto-saves into the active profile.
    set_eq_preamp(&mut s, 0, -5.0);
    assert_eq!(
        s.profile_set.active_chain().unwrap().units[0]
            .as_eq()
            .unwrap()
            .preamp_db,
        -5.0,
        "an edit writes through to the active profile"
    );

    // A new profile starts empty and becomes active.
    new_profile(&mut s);
    assert_eq!(s.profile_set.len(), 2);
    assert_eq!(s.profile_set.active_index(), 1);
    assert!(s.dsp_units.is_empty(), "a new profile has an empty chain");

    // Switching back restores the first profile's chain.
    switch_profile(&mut s, 0);
    assert_eq!(s.profile_set.active_index(), 0);
    assert_eq!(
        s.dsp_units[0].as_eq().unwrap().preamp_db,
        -5.0,
        "switching reloads the profile's chain"
    );

    // Duplicate carries the chain under "<name> copy" and switches to the copy;
    // editing the copy leaves the original untouched.
    duplicate_profile(&mut s);
    assert_eq!(s.profile_set.len(), 3);
    let dup = s.profile_set.active_index();
    assert!(
        s.profile_set.profiles()[dup].name.ends_with("copy"),
        "copy is suffixed"
    );
    assert_eq!(s.dsp_units[0].as_eq().unwrap().preamp_db, -5.0);
    set_eq_preamp(&mut s, 0, 2.0);
    assert_eq!(
        s.profile_set.profiles()[dup].chain.units[0]
            .as_eq()
            .unwrap()
            .preamp_db,
        2.0
    );
    assert_eq!(
        s.profile_set.profiles()[0].chain.units[0]
            .as_eq()
            .unwrap()
            .preamp_db,
        -5.0,
        "the original profile is untouched by edits to the copy"
    );

    // Rename the active profile (disambiguated against siblings).
    rename_profile(&mut s, dup, "Studio".into());
    assert_eq!(s.profile_set.profiles()[dup].name, "Studio");

    // Delete drops the active and switches to a neighbour; the last can't be deleted.
    let before = s.profile_set.len();
    delete_profile(&mut s);
    assert_eq!(s.profile_set.len(), before - 1);
    while s.profile_set.len() > 1 {
        delete_profile(&mut s);
    }
    delete_profile(&mut s);
    assert_eq!(s.profile_set.len(), 1, "the last profile can't be deleted");
}

/// A profile round-trips through the portable JSON, and importing a file appends it
/// as a new (disambiguated) profile that becomes the live one.
#[test]
fn profile_json_round_trips_and_import_appends_disambiguated() {
    // Config-level: profile → JSON → profile preserves name + chain.
    let studio = Profile::new(
        "Studio",
        DspChain::new(vec![DspUnit::Eq(EqUnit {
            preamp_db: -3.0,
            ..EqUnit::default()
        })]),
    );
    let json = config::profile_to_json(&studio).unwrap();
    assert_eq!(config::profile_from_json(&json).unwrap(), studio);

    // State-level: importing a file appends + switches; a clashing name is suffixed.
    let _g = config::use_test_config_dir();
    let mut s = State::new(PlayerHandle::offline());
    // Known starting state, set explicitly.
    s.profile_set = ProfileSet::new(
        vec![Profile::new(
            "Default",
            DspChain::new(vec![DspUnit::Eq(EqUnit::default())]),
        )],
        0,
    );
    s.dsp_units = s.profile_set.active_chain().unwrap().units.clone();

    let clash = config::profile_to_json(&Profile::new(
        "Default",
        DspChain::new(vec![DspUnit::Eq(EqUnit {
            preamp_db: 4.0,
            ..EqUnit::default()
        })]),
    ))
    .unwrap();
    let path = std::env::temp_dir().join(format!("soul-profile-in-{}.json", std::process::id()));
    std::fs::write(&path, clash).unwrap();
    import_profile(&mut s, &path);
    let _ = std::fs::remove_file(&path);

    assert_eq!(s.profile_set.len(), 2, "import appended a profile");
    assert_eq!(s.profile_set.active_index(), 1, "and switched to it");
    assert_eq!(
        s.profile_set.profiles()[1].name,
        "Default 2",
        "the clashing name is disambiguated"
    );
    assert_eq!(
        s.dsp_units[0].as_eq().unwrap().preamp_db,
        4.0,
        "the imported chain is live"
    );
}

/// Exporting the active profile to a real file and importing it back reproduces the
/// whole chain (name disambiguated) and the imported profile goes live on the engine.
#[test]
fn profile_export_then_import_round_trips_through_a_file_and_goes_live() {
    let _g = config::use_test_config_dir();
    let mut s = State::new(PlayerHandle::offline());
    // This test asserts the pushed chain equals the profile byte-for-byte; per-card
    // auto-headroom (default on) would attenuate an enabled boosting unit, so these cards
    // opt out of it (the flag round-trips, so the stored chain matches the pushed one).
    s.profile_set = ProfileSet::new(
        vec![Profile::new(
            "Mastering",
            DspChain::new(vec![
                DspUnit::Eq(EqUnit {
                    preamp_db: -3.5,
                    name: Some("low".into()),
                    auto_headroom: false,
                    ..EqUnit::default()
                }),
                DspUnit::Eq(EqUnit {
                    preamp_db: 1.0,
                    auto_headroom: false,
                    ..EqUnit::default()
                }),
            ]),
        )],
        0,
    );
    s.dsp_units = s.profile_set.active_chain().unwrap().units.clone();
    let original = s.profile_set.profiles()[0].chain.clone();

    let path = std::env::temp_dir().join(format!("soul-profile-rt-{}.json", std::process::id()));
    export_profile(&s, &path);
    assert!(path.exists(), "export wrote the file");

    import_profile(&mut s, &path);
    let _ = std::fs::remove_file(&path);

    assert_eq!(s.profile_set.len(), 2, "import appended a profile");
    assert_eq!(s.profile_set.active_index(), 1, "and switched to it");
    assert_eq!(
        s.profile_set.profiles()[1].name,
        "Mastering 2",
        "the re-imported name is disambiguated"
    );
    assert_eq!(
        s.profile_set.profiles()[1].chain,
        original,
        "the whole chain survives export → file → import"
    );
    assert_eq!(
        s.host.dsp_chain().units,
        original.units,
        "the imported profile is live on the engine"
    );
}

/// Switching profiles while playback is live reloads the chain AND pushes it to the
/// engine with a `generation` bump (what makes the device sink re-apply mid-stream);
/// playback keeps running across the switch.
#[test]
fn switching_profiles_while_playing_pushes_the_new_chain_to_the_engine() {
    let _g = config::use_test_config_dir();
    let mut s = populated_state();
    // Asserts the engine holds the switched-to chain exactly; per-card auto-headroom
    // (default on) would attenuate an enabled boosting unit's preamp, so these cards opt
    // out (the flag round-trips, so the stored and pushed chains match).
    s.profile_set = ProfileSet::new(
        vec![
            Profile::new(
                "Flat",
                DspChain::new(vec![DspUnit::Eq(EqUnit {
                    preamp_db: 0.0,
                    enabled: false,
                    auto_headroom: false,
                    ..EqUnit::default()
                })]),
            ),
            Profile::new(
                "Loud",
                DspChain::new(vec![DspUnit::Eq(EqUnit {
                    preamp_db: 9.0,
                    enabled: true,
                    auto_headroom: false,
                    ..EqUnit::default()
                })]),
            ),
        ],
        0,
    );
    s.dsp_units = s.profile_set.active_chain().unwrap().units.clone();
    apply_dsp(&mut s); // seed the engine with the active (Flat) chain

    // Simulate live playback.
    s.playing = true;
    s.now_playing_id = s.library.first().map(|t| t.id);

    assert_eq!(
        s.host.dsp_chain().units,
        s.profile_set.profiles()[0].chain.units,
        "the engine holds the active (Flat) chain"
    );
    let gen_before = s.host.dsp_chain().generation;

    switch_profile(&mut s, 1);

    assert!(s.playing, "playback keeps running across the switch");
    assert_eq!(s.profile_set.active_index(), 1);
    assert_eq!(
        s.dsp_units,
        s.profile_set.profiles()[1].chain.units,
        "the live chain is now Loud"
    );
    let live = s.host.dsp_chain();
    assert_eq!(
        live.units,
        s.profile_set.profiles()[1].chain.units,
        "the engine received the switched chain"
    );
    assert!(
        live.generation > gen_before,
        "a generation bump tells the sink to re-apply live"
    );
}

/// The profile bar renders its switcher + action buttons; switching via the dropdown
/// makes the chosen profile's chain live; and Rename opens the inline field.
#[test]
fn profile_bar_renders_switches_and_renames() {
    let _g = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Audio;
    s.profile_set = ProfileSet::new(
        vec![
            Profile::new(
                "Studio",
                DspChain::new(vec![DspUnit::Eq(EqUnit {
                    preamp_db: -5.0,
                    ..EqUnit::default()
                })]),
            ),
            Profile::new(
                "Bass",
                DspChain::new(vec![DspUnit::Eq(EqUnit {
                    preamp_db: 6.0,
                    ..EqUnit::default()
                })]),
            ),
        ],
        0,
    );
    s.dsp_units = s.profile_set.active_chain().unwrap().units.clone();
    s.dsp_expanded = vec![false];
    s.eq_bands_expanded = vec![true];
    let mut rt = Runtime::new(s, view, (1300.0, 900.0), env);
    rt.frame(0.0);

    // The bar + each control renders.
    for key in [
        "profile-bar",
        "profile-new",
        "profile-duplicate",
        "profile-rename",
        "profile-delete",
        "profile-import",
        "profile-export",
    ] {
        assert!(rt.find(key).is_some(), "{key} renders");
    }

    // Open the switcher and pick "Bass" (index 1) → it becomes active and live.
    click_key(&mut rt, "profile-picker");
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    click_key(&mut rt, "profile-picker-opt-1");
    rt.frame(0.0);
    assert_eq!(
        rt.state.profile_set.active_index(),
        1,
        "picking an entry switches profile"
    );
    assert_eq!(
        rt.state.dsp_units[0].as_eq().unwrap().preamp_db,
        6.0,
        "the chosen profile's chain is now live"
    );

    // Rename opens the inline editor field (distinct key from the Rename button).
    click_key(&mut rt, "profile-rename");
    rt.frame(0.0);
    assert!(
        rt.state.profile_rename.is_some(),
        "Rename opens the inline editor"
    );
    assert!(
        rt.find("profile-rename-field").is_some(),
        "the inline rename field renders"
    );
}

/// Reorder snaps to the card UNDER the pointer, not a fixed row height: dragging a
/// collapsed card deep into a tall EXPANDED card lands it at that card's slot. A
/// fixed dy→slot mapping over-counts the expanded card's height and clamps the drop
/// to the chain's end instead, this is the "dragging isn't exact" bug.
#[test]
fn reorder_snaps_to_the_hovered_card_regardless_of_height() {
    let _guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Audio;
    s.dsp_units = vec![
        DspUnit::Eq(EqUnit::default()),
        DspUnit::Eq(EqUnit::default()),
        DspUnit::Eq(EqUnit::default()),
    ];
    set_dsp_unit_enabled(&mut s, 0, true);
    set_dsp_unit_enabled(&mut s, 1, true);
    set_dsp_unit_enabled(&mut s, 2, true);
    // Unit 1 EXPANDED (tall: preamp + graph + band table); 0 and 2 collapsed. Tag
    // each unit with a distinct preamp so we can see where it lands post-reorder.
    s.dsp_expanded = vec![false, true, false];
    set_eq_preamp(&mut s, 0, -6.0);
    set_eq_preamp(&mut s, 1, 0.0);
    set_eq_preamp(&mut s, 2, 6.0);
    let mut rt = Runtime::new(s, view, (1500.0, 2600.0), env);
    rt.frame(0.0);
    // Drag unit 0's grip DEEP into unit 1's expanded body (far past one row height).
    let (gx, gy0) = rt.find("dsp-grip-0").expect("unit 0's grip");
    let (_, gy1) = rt.find("dsp-grip-1").expect("unit 1's grip");
    let into_body = gy1 + 160.0;
    rt.pointer_down(gx, gy0);
    rt.pointer_move(gx, into_body);
    rt.frame(0.0);
    rt.pointer_up(gx, into_body);
    rt.frame(0.0);
    // Unit 0 landed AT unit 1 (the hovered card) → order [1, 0, 2]; NOT clamped to
    // the chain's end ([1, 2, 0]) as the old fixed-height mapping would.
    let preamps: Vec<f32> = rt
        .state
        .dsp_units
        .iter()
        .map(|u| u.as_eq().expect("eq unit").preamp_db)
        .collect();
    assert_eq!(
        preamps,
        vec![0.0, -6.0, 6.0],
        "the dragged card dropped onto the hovered expanded card, not past it"
    );
}

/// The band table collapses within an open card: its chevron hides the band rows
/// while the response graph stays.
#[test]
fn the_band_table_collapses_within_a_card() {
    let _guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Audio;
    s.dsp_units = vec![DspUnit::Eq(EqUnit {
        bands: soul_player_host::default_bands().to_vec(),
        preamp_db: 0.0,
        enabled: true,
        auto_headroom: true,
        name: None,
    })];
    s.dsp_expanded = vec![true];
    s.eq_bands_expanded = vec![true];
    let mut rt = Runtime::new(s, view, (1200.0, 2600.0), env);
    rt.frame(0.0);
    assert!(
        rt.find("eq-band-row-0-0").is_some(),
        "band rows show when the table is expanded"
    );
    // Collapse the band table via its chevron.
    click_key(&mut rt, "eq-bands-expand-0");
    rt.frame(0.0);
    assert!(
        !rt.state.eq_bands_expanded[0],
        "the chevron collapsed the band table"
    );
    assert!(
        rt.find("eq-band-row-0-0").is_none(),
        "band rows are hidden when collapsed"
    );
    assert!(
        rt.find("eq-graph-0").is_some(),
        "the response graph stays visible"
    );
}

/// Two expanded EQ cards are fully independent: editing a band in card 1 leaves
/// card 0's bands untouched, and both graphs render their own namespaced nodes.
#[test]
fn two_expanded_eq_cards_edit_independently() {
    let _guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Audio;
    // Two EQ units, both enabled, both with the full default band set, both open.
    s.dsp_units = vec![
        DspUnit::Eq(EqUnit::default()),
        DspUnit::Eq(EqUnit::default()),
    ];
    for unit in s.dsp_units.iter_mut().take(2) {
        let eq = unit.as_eq_mut().unwrap();
        eq.enabled = true;
        eq.bands = soul_player_host::default_bands().to_vec();
    }
    s.dsp_expanded = vec![true, true];
    s.dsp_active = Some(1); // arm card 1, the one this test scrolls
    let mut rt = Runtime::new(s, view, (1500.0, 4200.0), env);
    rt.frame(0.0);
    // Both graphs render their own nodes, namespaced by unit.
    for key in ["eq-node-0-0", "eq-node-0-7", "eq-node-1-0", "eq-node-1-7"] {
        assert!(rt.find(key).is_some(), "both graphs render {key}");
    }
    let u0_before = rt.state.dsp_units[0].as_eq().unwrap().bands[0].freq;
    let u1_before = rt.state.dsp_units[1].as_eq().unwrap().bands[0].freq;
    // Scroll card 1's band-0 frequency box up, only unit 1 changes.
    let (x, y) = rt
        .find("eq-num-freq-1-0")
        .expect("card 1's band-0 freq box renders");
    rt.wheel_event(WheelEvent::new(0.0, -10.0).at(x, y));
    rt.frame(0.0);
    let u1_after = rt.state.dsp_units[1].as_eq().unwrap().bands[0].freq;
    let u0_after = rt.state.dsp_units[0].as_eq().unwrap().bands[0].freq;
    assert!(
        u1_after > u1_before,
        "scrolling card 1 raised its own band ({u1_before} -> {u1_after})"
    );
    assert_eq!(
        u0_after, u0_before,
        "card 0's bands are untouched by editing card 1"
    );
}

/// Importing an AutoEQ profile replaces the bands + preamp and enables the EQ;
/// exporting round-trips the format.
#[test]
fn importing_and_exporting_an_autoeq_profile() {
    let _guard = config::use_test_config_dir();
    let dir = std::env::temp_dir();
    let path = dir.join(format!("soul-eq-in-{}.txt", std::process::id()));
    std::fs::write(
        &path,
        "Preamp: -5.0 dB\n\
             Filter 1: ON PK Fc 120 Hz Gain 4.0 dB Q 1.00\n\
             Filter 2: ON HSC Fc 8000 Hz Gain -3.0 dB Q 0.70\n",
    )
    .unwrap();
    let mut s = populated_state();
    import_eq(&mut s, 0, &path);
    assert!(active_eq(&s).enabled, "import enables the EQ");
    assert_eq!(active_eq(&s).bands.len(), 2, "both filters import");
    assert!(
        (active_eq(&s).preamp_db + 5.0).abs() < 0.11,
        "preamp imported: {}",
        active_eq(&s).preamp_db
    );
    assert_eq!(active_eq(&s).bands[0].kind, BandKind::Peaking);
    assert!((active_eq(&s).bands[0].freq - 120.0).abs() < 1.0);
    assert_eq!(active_eq(&s).bands[1].kind, BandKind::HighShelf);
    // Export writes a re-importable profile.
    let out = dir.join(format!("soul-eq-out-{}.txt", std::process::id()));
    export_eq(&s, 0, &out);
    let txt = std::fs::read_to_string(&out).unwrap();
    assert!(
        txt.contains("Filter 1: ON PK Fc 120 Hz"),
        "exported profile round-trips: {txt}"
    );
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(&out);
}

/// End-to-end: clicking **Import** opens an open-file dialog; answering it with
/// a profile path imports the bands + preamp and enables the EQ, exercising the
/// real `eq-import` button → `tx.open_file` → the runtime's scripted dialog →
/// the `import_eq` callback.
#[test]
fn e2e_importing_an_autoeq_profile_through_the_button() {
    let _guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let path = std::env::temp_dir().join(format!("soul-eq-e2e-in-{}.txt", std::process::id()));
    std::fs::write(
        &path,
        "Preamp: -4.0 dB\nFilter 1: ON PK Fc 440 Hz Gain 6.0 dB Q 1.50\n",
    )
    .unwrap();
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Audio;
    s.dsp_expanded = vec![true];
    let mut rt = Runtime::new(s, view, (1100.0, 2200.0), env);
    rt.frame(0.0);
    // Press Import → an open-file dialog is pending.
    click_key(&mut rt, "eq-import-0");
    rt.frame(0.0);
    let (kind, _opts) = rt.file_dialog().expect("Import opens a file dialog");
    assert_eq!(kind, FileDialogKind::Open);
    // Answer it with our profile; the import callback runs on the next frame.
    rt.resolve_file_dialog(Some(path.clone())).unwrap();
    rt.frame(0.0);
    assert!(active_eq(&rt.state).enabled, "import enabled the EQ");
    assert_eq!(active_eq(&rt.state).bands.len(), 1);
    assert_eq!(active_eq(&rt.state).bands[0].kind, BandKind::Peaking);
    assert!((active_eq(&rt.state).bands[0].freq - 440.0).abs() < 1.0);
    assert!((active_eq(&rt.state).preamp_db + 4.0).abs() < 0.11);
    let _ = std::fs::remove_file(&path);
}

/// End-to-end: clicking **Export** opens a save dialog; answering it writes a
/// re-importable ParametricEQ profile of the current EQ.
#[test]
fn e2e_exporting_an_autoeq_profile_through_the_button() {
    let _guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Audio;
    s.dsp_expanded = vec![true];
    active_eq_mut(&mut s).bands = soul_player_host::default_bands().to_vec();
    active_eq_mut(&mut s).bands[4].gain_db = 5.0; // the 2 kHz bell
    active_eq_mut(&mut s).preamp_db = -1.0;
    let mut rt = Runtime::new(s, view, (1100.0, 2200.0), env);
    rt.frame(0.0);
    click_key(&mut rt, "eq-export-0");
    rt.frame(0.0);
    let (kind, _opts) = rt.file_dialog().expect("Export opens a file dialog");
    assert_eq!(kind, FileDialogKind::Save);
    let out = std::env::temp_dir().join(format!("soul-eq-e2e-out-{}.txt", std::process::id()));
    rt.resolve_file_dialog(Some(out.clone())).unwrap();
    rt.frame(0.0);
    let txt = std::fs::read_to_string(&out).expect("export wrote the file");
    assert!(txt.contains("Preamp: -1.0 dB"), "wrote the preamp: {txt}");
    assert!(
        txt.contains("Fc 2000 Hz Gain 5.0 dB"),
        "wrote the 2 kHz bell: {txt}"
    );
    let _ = std::fs::remove_file(&out);
}

/// Build Settings → Audio in a short window so its stage cards overflow the
/// viewport and it must scroll. Returns the ready runtime (live waker set, one
/// frame drawn) so the scroll callback has run and the thumb is laid out.
fn overflowing_audio_settings(height: f32) -> Runtime<State> {
    use soul_player_host::{SignalPath, SourceFormat};
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Settings;
    s.settings_tab = SettingsTab::Audio;
    s.signal_path = Some(SignalPath {
        source: SourceFormat::Pcm { bits: 24 },
        codec: SourceCodec::Pcm,
        decoded_rate: 96_000,
        decoded_bits: 24,
        channels: 2,
        replay_gain_db: 0.0,
        device_rate: 96_000,
        resampling: false,
        output_bits: 24,
        exclusive: false,
        loudness: None,
    });
    let mut rt = Runtime::new(s, view, (1100.0, height), env);
    // Live-bound thumb rects need a waker to land; the engine's own scrollbar
    // test does the same before framing.
    rt.set_live_waker(std::sync::Arc::new(|| {}));
    rt.frame(0.0);
    rt
}

/// When the Settings content overflows, a scrollbar thumb renders in the
/// viewport's right gutter with real height.
#[test]
fn settings_scroll_shows_a_scrollbar_thumb_when_content_overflows() {
    let rt = overflowing_audio_settings(420.0);
    let (thumb, _) = rt
        .presented("settings-scrollbar")
        .expect("the scrollbar thumb renders over overflowing content");
    assert!(
        thumb[3] > 0.0,
        "the thumb has height when content overflows, got {thumb:?}"
    );
    let (vp, _) = rt
        .presented("settings-scroll")
        .expect("the scroll viewport renders");
    // The thumb sits in the right half of the viewport (its gutter), not over
    // the cards on the left.
    assert!(
        thumb[0] > vp[0] + vp[2] * 0.5,
        "thumb hugs the right gutter: thumb {thumb:?} viewport {vp:?}"
    );
}

/// Scrolling to the end leaves a margin below the last stage card, the
/// content's bottom padding travels with it instead of sitting flush.
#[test]
fn settings_scroll_leaves_a_bottom_margin_below_the_last_card() {
    let mut rt = overflowing_audio_settings(420.0);
    rt.update(|_, tx| tx.scroll_to_instant("settings-scroll", 0.0, 100_000.0));
    rt.frame(0.0);
    let (vp, _) = rt
        .presented("settings-scroll")
        .expect("the scroll viewport renders");
    let (last, _) = rt
        .presented("sp-stage-exclusive")
        .expect("the last stage card is scrolled into view");
    let margin = (vp[1] + vp[3]) - (last[1] + last[3]);
    assert!(
        margin > 8.0,
        "the last card clears the viewport bottom (margin {margin}): viewport {vp:?} card {last:?}"
    );
}

/// Build Library in a short window so its ~38-track testdata list overflows
/// the viewport and must scroll. Returns the ready runtime (live waker set,
/// one frame drawn) so the scroll callback has run and the thumb is laid out.
fn overflowing_library(height: f32) -> Runtime<State> {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    s.route = Route::Library;
    let mut rt = Runtime::new(s, view, (1100.0, height), env);
    // Live-bound thumb rects need a waker to land (same as the settings test).
    rt.set_live_waker(std::sync::Arc::new(|| {}));
    rt.frame(0.0);
    rt
}

/// When the track list overflows, a scrollbar thumb lays out in the right
/// gutter with real height.
#[test]
fn library_scroll_shows_a_scrollbar_thumb_when_content_overflows() {
    let rt = overflowing_library(300.0);
    let (thumb, _) = rt
        .presented("library-scrollbar")
        .expect("the library scrollbar thumb lays out over an overflowing list");
    assert!(
        thumb[3] > 0.0,
        "the thumb has height when content overflows, got {thumb:?}"
    );
}

/// The title-bar band sits at the top, `HEIGHT` tall, over the content only,
/// to the right of the sidebar, reaching the window's right edge (where the
/// Windows caption buttons live).
#[test]
fn titlebar_band_renders_over_the_content() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let s = populated_state();
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    let (bar, _) = rt
        .presented("titlebar")
        .expect("the title-bar band renders");
    assert!(bar[1].abs() < 1.0, "band sits at the top, got y={}", bar[1]);
    assert!(
        (bar[3] - views::titlebar::HEIGHT).abs() < 1.0,
        "band is HEIGHT tall, got h={}",
        bar[3]
    );
    assert!(
        bar[0] > 1.0,
        "band starts right of the sidebar, got x={}",
        bar[0]
    );
    assert!(
        (bar[0] + bar[2] - 1100.0).abs() < 1.0,
        "band reaches the window's right edge, got right={}",
        bar[0] + bar[2]
    );
}

/// The band's open content area keeps clear of the Windows caption buttons at
/// the trailing edge, as reported through `Cx::chrome_insets`.
#[test]
fn titlebar_content_clears_the_trailing_controls() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let s = populated_state();
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    let mut insets = rune::ChromeInsets::default();
    insets.trailing = 138.0; // Windows caption buttons
    insets.height = views::titlebar::HEIGHT;
    rt.set_chrome_insets(insets);
    rt.frame(0.0);
    let (content, _) = rt
        .presented("titlebar-content")
        .expect("the band content area renders");
    assert!(
        content[0] + content[2] <= 1100.0 - 138.0 + 0.5,
        "content clears the trailing (Windows) controls, right={}",
        content[0] + content[2]
    );
}

/// On Windows (trailing inset > 0) the band draws its own `_ [] X` glyphs over
/// the native caption buttons, hard against the window's right edge.
#[test]
fn windows_caption_glyphs_sit_at_the_right_edge() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(populated_state(), view, (1100.0, 720.0), env);
    let mut insets = rune::ChromeInsets::default();
    insets.trailing = 138.0; // three Windows caption buttons
    insets.height = views::titlebar::HEIGHT;
    rt.set_chrome_insets(insets);
    rt.settle_all();
    rt.frame(0.0);

    let (close, _op) = rt
        .presented("caption-close")
        .expect("the close glyph renders over the native button");
    assert!(
        (close[0] + close[2] - 1100.0).abs() < 2.0,
        "close glyph sits at the right edge, got right={}",
        close[0] + close[2]
    );
}

/// The custom caption glyphs are always visible (native Windows 11 behavior):
/// where the app draws its own controls (trailing inset > 0), all three render
/// at full opacity with no hover needed. (Hover-to-reveal was removed: the
/// native caption buttons are a non-client region the app's hover group can't
/// track, so a reveal blanks the button exactly as you reach for it.)
#[test]
fn windows_caption_glyphs_are_always_visible() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(populated_state(), view, (1100.0, 720.0), env);
    let mut insets = rune::ChromeInsets::default();
    insets.trailing = 138.0;
    insets.height = views::titlebar::HEIGHT;
    rt.set_chrome_insets(insets);
    rt.settle_all();
    rt.frame(0.0);

    for key in ["caption-min", "caption-max", "caption-close"] {
        let (_el, op) = rt
            .presented(key)
            .unwrap_or_else(|| panic!("the {key} glyph renders"));
        assert!(op > 0.9, "{key} is fully visible at rest, opacity {op}");
    }
}

/// The custom caption glyphs render only where the app draws its own controls
/// (trailing chrome inset > 0, i.e. Windows), not under a native frame.
#[test]
fn caption_glyphs_only_where_the_app_draws_controls() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    // Custom controls (trailing inset set): glyphs present.
    let mut rt = Runtime::new(populated_state(), view, (1100.0, 720.0), env);
    let mut insets = rune::ChromeInsets::default();
    insets.trailing = 138.0;
    insets.height = views::titlebar::HEIGHT;
    rt.set_chrome_insets(insets);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        rt.presented("caption-close").is_some(),
        "glyphs show where the app draws its own controls"
    );

    // No trailing inset. On macOS/Windows that means the native frame owns
    // the controls, so the app draws none. On Linux it means the opposite:
    // nothing owns them (Rune's custom titlebar places controls on
    // macOS/Windows only), so the app must draw its own working buttons,
    // see `titlebar::DRAWS_OWN_CAPTION_BUTTONS`.
    let mut rt2 = Runtime::new(populated_state(), view, (1100.0, 720.0), env);
    rt2.frame(0.0);
    rt2.settle_all();
    rt2.frame(0.0);
    if cfg!(target_os = "linux") {
        assert!(
            rt2.presented("caption-close").is_some(),
            "Linux has no native controls, so the app draws its own"
        );
    } else {
        assert!(
            rt2.presented("caption-close").is_none(),
            "no custom glyphs under a native frame"
        );
    }
}

/// The left sidebar runs to the very top of the window (no strip above it),
/// and `"app-root"` still spans the window width that mobile detection reads.
#[test]
fn sidebar_runs_to_the_top() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let s = populated_state();
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    let (root, _) = rt.presented("app-root").expect("app-root renders");
    let (sidebar, _) = rt.presented("sidebar").expect("the sidebar renders");
    assert!(
        (root[2] - 1100.0).abs() < 1.0,
        "app-root is window-width, got {}",
        root[2]
    );
    assert!(
        sidebar[1].abs() < 1.0,
        "sidebar runs to the top, got y={}",
        sidebar[1]
    );
    assert!(
        sidebar[0].abs() < 1.0,
        "sidebar starts at the left edge, got x={}",
        sidebar[0]
    );
}

/// The scrollbar is invisible while the list sits at rest and fades in only
/// while the pointer is over the list container, a clean resting list.
#[test]
fn library_scrollbar_is_hidden_at_rest_and_revealed_on_hover() {
    let mut rt = overflowing_library(300.0);
    rt.settle_all();
    rt.frame(0.0);
    let (_r, rest_op) = rt
        .presented("library-scrollbar")
        .expect("the thumb element exists even at rest");
    assert!(
        rest_op < 0.05,
        "the scrollbar is hidden at rest, opacity {rest_op}"
    );

    // Hover anywhere inside the track list.
    let (x, y) = rt.find("tracks").expect("the track-list viewport");
    rt.pointer_move(x, y);
    rt.settle_all();
    rt.frame(0.0);
    let (_r2, hover_op) = rt
        .presented("library-scrollbar")
        .expect("the thumb element exists while hovering");
    assert!(
        hover_op > 0.9,
        "the scrollbar is revealed while hovering the list, opacity {hover_op}"
    );
}

/// The thumb rides the scroll: jumping to the bottom drops it down the gutter.
#[test]
fn library_scrollbar_thumb_follows_scroll_to_the_bottom() {
    let mut rt = overflowing_library(300.0);
    let (top, _) = rt
        .presented("library-scrollbar")
        .expect("the thumb lays out at the top");
    rt.update(|_, tx| tx.scroll_to_instant("tracks", 0.0, 100_000.0));
    rt.frame(0.0);
    let (bottom, _) = rt
        .presented("library-scrollbar")
        .expect("the thumb lays out after scrolling");
    assert!(
        bottom[1] > top[1] + 1.0,
        "the thumb moved down as the list scrolled: top {top:?} bottom {bottom:?}"
    );
}

/// Dragging the thumb itself down scrolls the list down, the thumb is a
/// handle, not just an indicator, and it follows the drag down the gutter.
#[test]
fn dragging_the_library_scrollbar_thumb_scrolls_the_list() {
    let mut rt = overflowing_library(300.0);
    let (thumb0, _) = rt
        .presented("library-scrollbar")
        .expect("the thumb lays out at the top");
    // Reveal it (hover) and let it fade in, then press on its centre, drag
    // down, release.
    let cx = thumb0[0] + thumb0[2] / 2.0;
    let cy = thumb0[1] + thumb0[3] / 2.0;
    rt.pointer_move(cx, cy);
    rt.settle_all();
    rt.frame(0.0);
    rt.pointer_down(cx, cy);
    rt.pointer_move(cx, cy + 80.0);
    rt.frame(0.0);
    rt.pointer_up(cx, cy + 80.0);
    rt.frame(0.0);
    let (thumb1, _) = rt
        .presented("library-scrollbar")
        .expect("the thumb lays out after the drag");
    assert!(
        thumb1[1] > thumb0[1] + 20.0,
        "dragging the thumb down scrolled the list: thumb {} -> {}",
        thumb0[1],
        thumb1[1]
    );
}

/// Dragging the thumb up from a scrolled position scrolls back toward the top.
#[test]
fn dragging_the_library_scrollbar_thumb_up_scrolls_back() {
    let mut rt = overflowing_library(300.0);
    rt.update(|_, tx| tx.scroll_to_instant("tracks", 0.0, 100_000.0));
    rt.frame(0.0);
    let (thumb0, _) = rt
        .presented("library-scrollbar")
        .expect("the thumb lays out near the bottom");
    let cx = thumb0[0] + thumb0[2] / 2.0;
    let cy = thumb0[1] + thumb0[3] / 2.0;
    rt.pointer_move(cx, cy);
    rt.settle_all();
    rt.frame(0.0);
    rt.pointer_down(cx, cy);
    rt.pointer_move(cx, cy - 80.0);
    rt.frame(0.0);
    rt.pointer_up(cx, cy - 80.0);
    rt.frame(0.0);
    let (thumb1, _) = rt
        .presented("library-scrollbar")
        .expect("the thumb lays out after the drag");
    assert!(
        thumb1[1] < thumb0[1] - 20.0,
        "dragging the thumb up scrolled back: thumb {} -> {}",
        thumb0[1],
        thumb1[1]
    );
}

/// While a thumb drag is held, the scrollbar stays visible even if the pointer
/// leaves the list (dragging off to the side must not fade it out mid-drag).
#[test]
fn library_scrollbar_stays_visible_while_dragging_off_the_list() {
    let mut rt = overflowing_library(300.0);
    let (thumb0, _) = rt
        .presented("library-scrollbar")
        .expect("the thumb lays out");
    let cx = thumb0[0] + thumb0[2] / 2.0;
    let cy = thumb0[1] + thumb0[3] / 2.0;
    rt.pointer_move(cx, cy); // hover reveals it
    rt.pointer_down(cx, cy); // grab the thumb
    // Keep holding, but drag the pointer off the list into the sidebar.
    rt.pointer_move(50.0, cy);
    rt.settle_all();
    rt.frame(0.0);
    let (_t, op) = rt
        .presented("library-scrollbar")
        .expect("the thumb while dragging off-list");
    rt.pointer_up(50.0, cy);
    assert!(
        op > 0.9,
        "the scrollbar stays visible while the drag continues off the list, opacity {op}"
    );
}

/// Build the sidebar queue with a long context so its list overflows the
/// panel and must scroll. Returns the ready runtime (waker set, one frame).
fn overflowing_queue(height: f32) -> Runtime<State> {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    scene_queue(&mut s);
    // Many context rows so the queue list overflows a short sidebar for sure.
    s.context_ids = s.library.iter().map(|t| t.id).collect();
    let mut rt = Runtime::new(s, view, (1100.0, height), env);
    rt.set_live_waker(std::sync::Arc::new(|| {}));
    rt.frame(0.0);
    rt
}

/// The queue thumb rides the scroll and stays within the viewport frame, the
/// regression this whole change fixes (it used to be dragged off the top as a
/// child of the scrolled content).
#[test]
fn queue_scrollbar_thumb_stays_in_the_viewport_while_scrolling() {
    let mut rt = overflowing_queue(1200.0);
    let (vp, _) = rt
        .presented("queue-content")
        .expect("the queue viewport renders");
    // The queue anchors at the bottom (`stick_bottom`: the next track sits
    // against now playing), so the thumb starts at the BOTTOM of its track.
    let (start, _) = rt
        .presented("queue-scrollbar")
        .expect("the queue thumb lays out");
    assert!(
        start[3] > 0.0,
        "precondition: the queue overflows, got {start:?}"
    );
    // Scroll to the top; the thumb must ride UP and stay inside the viewport.
    rt.update(|_, tx| tx.scroll_to_instant("queue-content", 0.0, 0.0));
    rt.frame(0.0);
    let (scrolled, _) = rt
        .presented("queue-scrollbar")
        .expect("the queue thumb after scroll");
    assert!(
        scrolled[1] < start[1] - 1.0,
        "the thumb moved up with the scroll: start {start:?} scrolled {scrolled:?}"
    );
    assert!(
        scrolled[1] >= vp[1] - 1.0 && scrolled[1] + scrolled[3] <= vp[1] + vp[3] + 1.0,
        "the thumb stays inside the viewport frame: thumb {scrolled:?} viewport {vp:?}"
    );
}

/// The queue scrollbar is hidden at rest and revealed only while the pointer
/// is over the queue list.
#[test]
fn queue_scrollbar_is_hidden_at_rest_and_revealed_on_hover() {
    let mut rt = overflowing_queue(500.0);
    rt.settle_all();
    rt.frame(0.0);
    let (_r, rest_op) = rt
        .presented("queue-scrollbar")
        .expect("the thumb exists at rest");
    assert!(rest_op < 0.05, "hidden at rest, opacity {rest_op}");

    let (x, y) = rt.find("queue-content").expect("the queue viewport");
    rt.pointer_move(x, y);
    rt.settle_all();
    rt.frame(0.0);
    let (_r2, hover_op) = rt
        .presented("queue-scrollbar")
        .expect("the thumb exists while hovering");
    assert!(
        hover_op > 0.9,
        "revealed while hovering the queue, opacity {hover_op}"
    );
}

/// Pressing the signal-path line opens the stage-by-stage panel: every stage
/// row renders, every pipeline stage is present (Exclusive output and DSP/EQ
/// now live, not "soon"), and the ReplayGain toggle flips the mode.
#[test]
fn signal_path_panel_opens_with_stages_and_rg_toggle() {
    use soul_player_host::{SignalPath, SourceFormat};
    // The RG toggle persists config, isolate it from the real settings dir.
    let _config_guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = populated_state();
    scene_queue(&mut s);
    s.signal_path = Some(SignalPath {
        source: SourceFormat::Dsd { rate_hz: 2_822_400 },
        codec: SourceCodec::Dsd,
        decoded_rate: 44_100,
        decoded_bits: 24,
        channels: 2,
        replay_gain_db: 0.0,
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
    s.replaygain_mode = ReplayGainMode::Off;
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(
        rt.find("signal-path-panel").is_none(),
        "the panel is closed initially"
    );

    // Press the line → the panel opens (settle its enter transition).
    click_key(&mut rt, "signal-path");
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        rt.state.signal_path_open,
        "pressing the line opens the panel"
    );
    assert!(rt.find("signal-path-panel").is_some(), "the panel renders");
    for k in [
        "sp-row-source",
        "sp-row-decode",
        "sp-row-replaygain",
        "sp-row-resample",
        "sp-row-output",
        "sp-row-exclusive", // live (bit-perfect) or dim "shared"
        "sp-row-dsp",       // live: accent "Active" or dim "Bypassed"
    ] {
        assert!(rt.find(k).is_some(), "stage row {k} renders");
    }

    // The per-track loudness & dynamic-range readouts render (#110): integrated
    // LUFS, LRA, true-peak, PLR, and the DR value.
    for k in [
        "signal-path-integrated",
        "signal-path-lra",
        "signal-path-truepeak",
        "signal-path-plr",
        "signal-path-dr",
    ] {
        assert!(rt.find(k).is_some(), "loudness row {k} renders");
    }

    // The ReplayGain toggle is the one real pipeline toggle: Off → Auto (the single
    // on-mode after the on/off rework).
    click_key(&mut rt, "sp-rg-toggle");
    rt.frame(0.0);
    assert_eq!(
        rt.state.replaygain_mode,
        ReplayGainMode::Auto,
        "the ReplayGain toggle turns it on"
    );
}

/// The signal-path panel adds the live loudness meter rows (#110): momentary +
/// short-term LUFS and the live peak, read from the host's `live_loudness()` tap.
/// They render only while a track plays, and are absent when stopped.
#[test]
fn signal_path_panel_shows_live_meter_rows_while_playing() {
    use soul_player_host::{SignalPath, SourceFormat};
    let _config_guard = config::use_test_config_dir();
    // Whether the live meter rows render in the open panel at a given `playing`.
    let live_rows_present = |playing: bool| {
        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut s = populated_state();
        scene_queue(&mut s);
        s.playing = playing;
        // loudness `None` isolates the LIVE rows from the static whole-track readouts.
        s.signal_path = Some(SignalPath {
            source: SourceFormat::Pcm { bits: 24 },
            codec: SourceCodec::Flac,
            decoded_rate: 44_100,
            decoded_bits: 24,
            channels: 2,
            replay_gain_db: 0.0,
            device_rate: 48_000,
            resampling: true,
            output_bits: 24,
            exclusive: false,
            loudness: None,
        });
        let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
        rt.frame(0.0);
        click_key(&mut rt, "signal-path");
        rt.settle_all();
        rt.frame(0.0);
        assert!(rt.find("signal-path-panel").is_some(), "the panel renders");
        [
            "signal-path-live-heading",
            "signal-path-momentary",
            "signal-path-shortterm",
            "signal-path-livepeak",
        ]
        .iter()
        .all(|k| rt.find(k).is_some())
    };
    assert!(
        live_rows_present(true),
        "the live meter rows render while a track plays"
    );
    assert!(
        !live_rows_present(false),
        "the live meter rows are absent when not playing"
    );
}

/// The language picker is the themed `views::dropdown`: pressing the trigger
/// opens a floating panel (mounted at the root, escaping the settings scroll
/// clip), the choices render, and picking one commits the locale + closes.
#[test]
fn language_dropdown_opens_renders_and_picks() {
    // Picking commits a non-"en" locale (German) globally for part of this
    // test, so hold the locale lock too (acquired BEFORE the config lock, the
    // documented order), otherwise it races a sibling test asserting a
    // localised string. Picking also writes config, hence the config lock.
    let _locale = config::use_test_locale("en");
    let _config_guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::Appearance;
    apply_locale("en");
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    // Closed: the trigger renders, no panel.
    assert!(
        rt.find("lang-picker").is_some(),
        "the language dropdown trigger renders"
    );
    assert!(
        rt.find("lang-picker-menu").is_none(),
        "the panel is closed initially"
    );
    // The language card is the last card; the theme preview grid above it is
    // tall, so bring the picker into view before clicking it.
    rt.update(|_, tx| tx.scroll_to_instant("settings-scroll", 0.0, 100_000.0));
    rt.frame(0.0);
    // Open it, then settle the panel's enter transition (it fades/scales in
    // from opacity 0, so it isn't hit-testable until the animation finishes).
    click_key(&mut rt, "lang-picker");
    rt.settle_all();
    rt.frame(0.0);
    assert_eq!(rt.state.open_dropdown.as_deref(), Some("lang-picker"));
    assert!(
        rt.find("lang-picker-menu").is_some(),
        "pressing the trigger opens the panel"
    );
    assert!(
        rt.find("lang-picker-opt-de").is_some(),
        "the panel lists the language choices"
    );
    // Pick German: commits the locale and closes.
    click_key(&mut rt, "lang-picker-opt-de");
    assert_eq!(rt.state.locale_pref, "de", "picking commits the locale");
    assert_eq!(rt.state.open_dropdown, None, "picking closes the dropdown");
}

/// A dropdown is light-dismiss, NOT a scroll-locking modal: an outside scroll or
/// Escape closes it (so a trigger deep in a scroll never locks the page).
#[test]
fn a_dropdown_light_dismisses_on_scroll_and_escape() {
    let _config_guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let open = |rt: &mut Runtime<State>| {
        // The language card is the last card; the theme preview grid above it
        // is tall, so bring the picker into view before clicking it.
        rt.update(|_, tx| tx.scroll_to_instant("settings-scroll", 0.0, 100_000.0));
        rt.frame(0.0);
        click_key(rt, "lang-picker");
        rt.settle_all();
        rt.frame(0.0);
        assert_eq!(rt.state.open_dropdown.as_deref(), Some("lang-picker"));
        assert!(rt.find("lang-picker-menu").is_some(), "the panel opened");
    };
    // Scrolling anywhere closes it (the backdrop's on_wheel).
    {
        let mut s = settings_state(&[], &[]);
        s.settings_tab = SettingsTab::Appearance;
        let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
        rt.frame(0.0);
        open(&mut rt);
        rt.wheel_event(WheelEvent::new(0.0, -20.0).at(80.0, 400.0));
        rt.frame(0.0);
        assert_eq!(
            rt.state.open_dropdown, None,
            "a scroll outside the panel closes the dropdown"
        );
    }
    // Escape closes it (the app key handler, wired as the real app does).
    {
        let mut s = settings_state(&[], &[]);
        s.settings_tab = SettingsTab::Appearance;
        let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
        rt.on_key = Some(handle_key);
        rt.frame(0.0);
        open(&mut rt);
        rt.key(KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        });
        rt.frame(0.0);
        assert_eq!(rt.state.open_dropdown, None, "Escape closes the dropdown");
    }
}

/// The add-source control is a themed `views::dropdown` menu: the trigger
/// renders on the Music Data tab and, when opened (the same press the language
/// picker uses), offers two real, focusable choices, "Local folder…" and
/// "Remote server…" (which opens the connect form, see
/// `remote_add_source_opens_the_connect_form`).
#[test]
fn add_source_menu_offers_local_and_remote_options() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::MusicData;
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    // Closed: the trigger renders, no panel.
    assert!(
        rt.find("add-source").is_some(),
        "the add-source menu trigger renders"
    );
    assert!(
        rt.find("add-source-menu").is_none(),
        "the menu is closed initially"
    );
    // Open it (same mechanism the language dropdown test uses), then settle the
    // panel's enter transition.
    click_key(&mut rt, "add-source");
    rt.settle_all();
    rt.frame(0.0);
    assert_eq!(rt.state.open_dropdown.as_deref(), Some("add-source"));
    // Local folder: a real, focusable choice.
    let local = el_info(&rt, "add-source-opt-local");
    assert!(local.focusable, "the Local folder item is focusable");
    // Remote server: also a real, focusable choice (it opens the connect form).
    let remote = el_info(&rt, "add-source-opt-remote");
    assert!(remote.focusable, "the Remote server item is focusable");
}

/// Activating "Remote server" in the add-source menu closes the menu and
/// opens the connect form: a labelled, focusable `remote-url` field and a
/// `remote-connect` button, each reachable by key with a non-empty
/// accessible label and an interactive role. There is no username/password
/// field, the password is entered in the system browser (OAuth), not the
/// app, so `remote-user`/`remote-pass` must not render at all. The actual
/// network connect (`PlayerHandle::add_remote_source`) is covered by the
/// host's `remote_e2e` integration test, this only proves the UI is
/// reachable, so it never touches the network.
#[test]
fn remote_add_source_opens_the_connect_form() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::MusicData;
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    click_key(&mut rt, "add-source");
    rt.settle_all();
    rt.frame(0.0);
    click_key(&mut rt, "add-source-opt-remote");
    rt.settle_all();
    rt.frame(0.0);
    assert!(rt.state.remote_form_open, "the connect form is open");
    assert!(
        rt.state.open_dropdown.is_none(),
        "opening the connect form closes the add-source menu"
    );
    for (key, role) in [("remote-url", "textbox"), ("remote-connect", "button")] {
        let info = el_info(&rt, key);
        assert!(info.focusable, "{key} is focusable");
        assert!(
            info.label.as_deref().is_some_and(|l| !l.is_empty()),
            "{key} carries a non-empty label"
        );
        assert_eq!(info.role, role, "{key} has an interactive role");
    }
    // The username/password fields are gone: this is a browser-login form
    // now, not a password form.
    assert!(
        rt.find("remote-user").is_none(),
        "remote-user no longer renders (login happens in the browser)"
    );
    assert!(
        rt.find("remote-pass").is_none(),
        "remote-pass no longer renders (login happens in the browser)"
    );
}

/// Investigation, pinned as a regression: the connect form's URL
/// field (`remote-url`, a plain `rune::TextEdit`/`text_input`, see
/// `settings::remote_field`) is a standard Rune text field, which
/// natively handles typing, Backspace, and the platform's primary edit
/// chords (`TextEdit::key`'s `Key::Command(_)` arm), Ctrl+A (⌘A on
/// macOS) selects the whole field (`anchor = 0`, `focus = text.len()`),
/// entirely inside the crate; the app wires none of it itself. This
/// drives the REAL open-form flow (menu click → "Remote server") and the
/// REAL key dispatch (`rt.key`, no app-level `on_key` needed, a focused
/// field claims its own chords first) to prove end to end that the form,
/// as actually wired (inside `.modal()` + `.focus_group()`), doesn't
/// block any of this: typing inserts, Backspace edits, and Ctrl+A
/// selects all.
#[test]
fn remote_connect_form_field_types_and_ctrl_a_selects_all() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::MusicData;
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    click_key(&mut rt, "add-source");
    rt.settle_all();
    rt.frame(0.0);
    click_key(&mut rt, "add-source-opt-remote");
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        rt.state.remote_url_buf.focused,
        "opening the form focuses the URL field (TextEdit::focused)"
    );

    let press = |rt: &mut Runtime<State>, key: Key| {
        rt.key(KeyEvent {
            key,
            mods: Mods::default(),
        });
        rt.frame(0.0);
    };
    for ch in "http://x.test".chars() {
        press(&mut rt, Key::Text(ch.to_string()));
    }
    assert_eq!(
        rt.state.remote_url_buf.text, "http://x.test",
        "typed characters reach the focused field"
    );
    press(&mut rt, Key::Backspace);
    assert_eq!(
        rt.state.remote_url_buf.text, "http://x.tes",
        "Backspace edits it like any other field"
    );

    rt.key(cmd_chord('a'));
    rt.frame(0.0);
    assert_eq!(
        rt.state.remote_url_buf.anchor, 0,
        "Ctrl+A/Cmd+A selects from the start"
    );
    assert_eq!(
        rt.state.remote_url_buf.focus,
        rt.state.remote_url_buf.text.len(),
        "…to the end: the whole field is selected"
    );

    // And it actually replaces the selection, proving this is a real
    // selection the field will act on (not just two numbers that happen
    // to bracket the text): typing now overwrites everything selected.
    press(&mut rt, Key::Text("y".into()));
    assert_eq!(
        rt.state.remote_url_buf.text, "y",
        "typing over a Ctrl+A selection replaces the whole field"
    );
}

/// First open of the Remote connect form must render as one fully formed
/// card, not with its content trailing far behind the card's own fade-in.
/// Before the fix, the card (`remote-form`) and everything it holds each
/// played their OWN entrance fade on mount, nested independently, so the
/// opacities multiplied with depth. A few real frames into the real
/// `+ Add Source → Remote` click flow, the card's own border/fill was
/// already ~28% visible while the Connect button, nested two levels
/// deeper inside it (card → button row → button), was still under 8%,
/// i.e. effectively invisible: the card read as rendering "cut", missing
/// its content, on the very first open (then settled fine moments later,
/// matching the user report). `instant_changes` on the scrim lands the
/// whole held subtree at once, so the card and its fields/buttons now
/// share a single fade instead of compounding. This checks a frame BEFORE
/// the fade settles (no `settle_all`), the only window where the old
/// desync, and thus the clip, was visible, and FAILS without the fix.
#[test]
fn remote_form_first_open_renders_fully_formed_before_it_settles() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::MusicData;
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    click_key(&mut rt, "add-source");
    rt.settle_all();
    rt.frame(0.0);
    // The real first-open click, then a few real-time frames into the
    // mount fade, deliberately NOT settled, so this is the frame the
    // user actually saw.
    click_key(&mut rt, "add-source-opt-remote");
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }

    let card = el_info(&rt, "remote-form");
    let url = el_info(&rt, "remote-url");
    let connect = el_info(&rt, "remote-connect");
    assert!(
        card.opacity > 0.05,
        "the card should already be visibly fading in by now (opacity={:.3})",
        card.opacity
    );
    assert!(
        (connect.opacity - card.opacity).abs() < 0.05,
        "the Connect button should fade in together with the card, not trail \
             far behind it (card={:.3} connect={:.3})",
        card.opacity,
        connect.opacity
    );
    assert!(
        (url.opacity - card.opacity).abs() < 0.05,
        "the url field should fade in together with the card (card={:.3} url={:.3})",
        card.opacity,
        url.opacity
    );

    // Geometric half of "first open clips": present, real-sized, and not
    // clipped by an ancestor's visible rect (the same signature
    // `horizontal_overflows` checks for elsewhere in this module).
    for key in ["remote-url", "remote-connect"] {
        let e = el_info(&rt, key);
        let [x, y, w, h] = e.rect;
        assert!(w > 0.0 && h > 0.0, "{key} has a real size");
        let [vx, vy, vw, vh] = e.visible;
        assert!(
            (vx - x).abs() < 1.0 && (vw - w).abs() < 1.0,
            "{key} clipped horizontally: rect={:?} visible={:?}",
            e.rect,
            e.visible
        );
        assert!(
            (vy - y).abs() < 1.0 && (vh - h).abs() < 1.0,
            "{key} clipped vertically: rect={:?} visible={:?}",
            e.rect,
            e.visible
        );
    }
}

/// While a connect attempt is in flight (`State::remote_connecting`), the
/// Connect button goes inert (nothing to press until the browser
/// round-trip returns) and a "waiting for your browser" status line
/// renders in the form, in place of where an error would show.
#[test]
fn remote_connect_form_shows_a_waiting_state_while_connecting() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::MusicData;
    s.remote_form_open = true;
    s.remote_connecting = true;
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    let connect = el_info(&rt, "remote-connect");
    assert!(
        !connect.focusable,
        "the Connect button is inert while a connect attempt is in flight"
    );
    assert!(
        rt.find("remote-connecting-status").is_some(),
        "a waiting-for-browser status line renders while connecting"
    );
}

/// Drain `config`'s persisted remote urls to empty: `save_remote` appends
/// and never overwrites, so, unlike most other settings, which fully
/// replace their field on save, a sibling test sharing this process-wide
/// config file could otherwise leave a stray url behind that breaks an
/// exact-equality (or "nothing persisted") assertion below.
fn drain_remotes() {
    for url in config::load_remotes() {
        config::remove_remote(&url);
    }
}

/// Inc 5 persistence: a successful connect (`apply_remote_connect`'s `Ok`
/// branch) persists the server url via `config::save_remote`, so it
/// reconnects on the next launch, and closes the form.
#[test]
fn apply_remote_connect_success_persists_the_url() {
    let _config_guard = config::use_test_config_dir();
    drain_remotes();
    let mut s = State::new(PlayerHandle::offline());
    s.remote_form_open = true;

    apply_remote_connect(&mut s, "http://example.test", Ok(()));

    assert_eq!(
        config::load_remotes(),
        vec!["http://example.test".to_string()],
        "a successful connect should persist the server url"
    );
    assert!(!s.remote_form_open, "a successful connect closes the form");
}

/// The failure counterpart: nothing is persisted, and the form stays open
/// with the error message so the user can fix a typo and retry.
#[test]
fn apply_remote_connect_failure_does_not_persist_the_url() {
    let _config_guard = config::use_test_config_dir();
    drain_remotes();
    let mut s = State::new(PlayerHandle::offline());
    s.remote_form_open = true;

    apply_remote_connect(
        &mut s,
        "http://example.test",
        Err(anyhow::anyhow!("connection refused")),
    );

    assert!(
        config::load_remotes().is_empty(),
        "a failed connect must not persist anything"
    );
    assert!(s.remote_form_open, "the form stays open on failure");
    assert_eq!(s.remote_error, Some("connection refused".to_string()));
}

/// Inc 5 startup reconnect: with no persisted remotes, `reconnect_remotes_on_startup`
/// is a no-op (early return) rather than touching the keychain or the network.
#[test]
fn reconnect_remotes_on_startup_with_nothing_persisted_is_a_noop() {
    let _config_guard = config::use_test_config_dir();
    drain_remotes();
    let mut s = State::new(PlayerHandle::offline());
    let sources_before = s.sources.clone();

    reconnect_remotes_on_startup(&mut s);

    assert_eq!(
        s.sources, sources_before,
        "nothing persisted means nothing to reconnect, so state is untouched"
    );
}

/// A persisted remote with no stored keychain credential (the common case
/// in a fresh test config dir) fails to reconnect, gracefully: no panic,
/// and the headless (no `app_handle`) path still refreshes `sources`/
/// `library` from the host's (unchanged) state afterward, same as a real
/// offline-remote launch would.
#[test]
fn reconnect_remotes_on_startup_with_an_unreachable_remote_does_not_crash() {
    let _config_guard = config::use_test_config_dir();
    drain_remotes();
    config::save_remote("http://unreachable-remote.invalid");
    let mut s = State::new(PlayerHandle::offline());

    reconnect_remotes_on_startup(&mut s);

    assert!(
            s.sources
                .iter()
                .all(|src| !matches!(&src.kind, SourceKind::Remote { url } if url == "http://unreachable-remote.invalid")),
            "a remote that never reconnected (no stored credential) is not added to Inner::remotes"
        );
}

/// A failed startup scan must RELEASE the open gate. The startup scan is the only
/// thing that clears `startup_scan_pending`; if it errored and was silently dropped,
/// the gate stayed true forever and every OS "Open With" file queued to `pending_open`
/// and never played. The failure handler releases the gate so opens resume.
#[test]
fn a_failed_startup_scan_releases_the_open_gate() {
    let _config_guard = config::use_test_config_dir();
    let mut s = State::new(PlayerHandle::offline());
    s.startup_scan_pending = true;

    startup_scan_failed(&mut s, anyhow::anyhow!("scan boom"));

    assert!(
        !s.startup_scan_pending,
        "a failed startup scan releases the gate so OS file-opens are not wedged forever"
    );
    assert!(
        s.pending_open.is_empty(),
        "nothing was queued, so there is nothing left pending"
    );
}

/// `scan_in_background` routes a failed op to its error handler instead of silently
/// dropping it (the old `if let Ok(up)` swallowed every Err). With no `app_handle`
/// the op runs synchronously, so the handler runs inline.
#[test]
fn scan_in_background_routes_a_failed_op_to_the_error_handler() {
    let _config_guard = config::use_test_config_dir();
    let mut s = State::new(PlayerHandle::offline());
    s.startup_scan_pending = true;

    scan_in_background(
        &mut s,
        |_h| Err(anyhow::anyhow!("boom")),
        apply_startup_scan,
        startup_scan_failed,
    );

    assert!(
        !s.startup_scan_pending,
        "the error handler ran (released the gate) rather than the Err being dropped"
    );
}

/// The Managed Library card renders on the Music Data tab with its destination
/// Browse button, template picker, example line, Multi-disc albums picker, and
/// Copy/Move strategy buttons.
#[test]
fn managed_library_card_renders() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::MusicData;
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    for k in [
        "managed-dest-browse",
        "managed-template",
        "managed-copy",
        "managed-move",
        "managed-example",
        "managed-multidisc",
    ] {
        assert!(rt.find(k).is_some(), "the Managed Library card shows {k}");
    }
}

/// The Layout caption reads "Layout", and the example shows a single-disc path
/// plus a multi-disc one that follows the Multi-disc albums choice (none for
/// `flat`, which has no album folder).
#[test]
fn managed_example_follows_the_multi_disc_choice() {
    let _locale = config::use_test_locale("en");
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let render = |template: &str| {
        let mut s = settings_state(&[], &[]);
        s.settings_tab = SettingsTab::MusicData;
        s.managed_template = template.to_string();
        let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
        rt.frame(0.0);
        rt
    };
    let text = |rt: &Runtime<State>, k: &str| el_info(rt, k).text;
    let rt = render("artist-album");
    assert_eq!(
        text(&rt, "managed-layout-caption").as_deref(),
        Some("Layout")
    );
    assert_eq!(
        text(&rt, "managed-example-path").as_deref(),
        Some("Daft Punk/Discovery/01 - One More Time.flac")
    );
    assert_eq!(
        text(&rt, "managed-example-multidisc").as_deref(),
        Some("Daft Punk/Discovery/1-01 - One More Time.flac")
    );
    let rt = render("artist-year-album+disc-folders");
    assert_eq!(
        text(&rt, "managed-example-multidisc").as_deref(),
        Some("Daft Punk/2001 - Discovery/Disc 1/01 - One More Time.flac")
    );
    let rt = render("flat");
    assert!(rt.find("managed-example-multidisc").is_none());
    assert_eq!(
        text(&rt, "managed-example-path").as_deref(),
        Some("Daft Punk - One More Time.flac")
    );
}

/// Picking a template preset from the dropdown commits its id to state and
/// persists it to config.
#[test]
fn selecting_a_template_preset_persists() {
    // Picking flows through `set_managed_template`, which writes config (to
    // this test thread's own config dir, never the user's real settings).
    let _config_guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::MusicData;
    // Tall enough that the managed-library card (below the Listening History and
    // Radio cards) is inside the viewport, a click only lands on a visible control.
    let mut rt = Runtime::new(s, view, (1100.0, 1800.0), env);
    rt.frame(0.0);
    // Open the template dropdown, then settle its enter transition (it fades in
    // from opacity 0, so the option isn't hit-testable until it finishes).
    click_key(&mut rt, "managed-template");
    rt.settle_all();
    rt.frame(0.0);
    assert_eq!(rt.state.open_dropdown.as_deref(), Some("managed-template"));
    // Pick the genre/artist/album preset.
    click_key(&mut rt, "managed-template-opt-genre-artist-album");
    assert_eq!(
        rt.state.managed_template, "genre-artist-album",
        "picking commits the preset id to state"
    );
    assert_eq!(rt.state.open_dropdown, None, "picking closes the dropdown");
    assert_eq!(
        config::load_managed_library().1,
        "genre-artist-album",
        "and persists the preset id to config"
    );
}

/// Layout lists only the base presets; the Multi-disc picker composes the
/// stored template id, which round-trips through config; `flat` hides it.
#[test]
fn multi_disc_choice_composes_and_persists_the_template() {
    let _config_guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::MusicData;
    // Tall enough that the managed-library card (below the Listening History and
    // Radio cards) is inside the viewport, a click only lands on a visible control.
    let mut rt = Runtime::new(s, view, (1100.0, 1800.0), env);
    rt.frame(0.0);
    click_key(&mut rt, "managed-template");
    rt.settle_all();
    rt.frame(0.0);
    assert!(rt.find("managed-template-opt-artist-album").is_some());
    assert!(
        rt.find("managed-template-opt-artist-album+disc-folders")
            .is_none(),
        "disc-folder variants are not layouts"
    );
    click_key(&mut rt, "managed-template-opt-genre-artist-album");
    rt.frame(0.0);
    click_key(&mut rt, "managed-multidisc");
    rt.settle_all();
    rt.frame(0.0);
    click_key(&mut rt, "managed-multidisc-opt-disc-folders");
    assert_eq!(rt.state.managed_template, "genre-artist-album+disc-folders");
    assert_eq!(
        config::load_managed_library().1,
        "genre-artist-album+disc-folders"
    );
    // Switching layout keeps the disc choice.
    rt.frame(0.0);
    click_key(&mut rt, "managed-template");
    rt.settle_all();
    rt.frame(0.0);
    click_key(&mut rt, "managed-template-opt-artist-album");
    assert_eq!(rt.state.managed_template, "artist-album+disc-folders");
    assert_eq!(
        config::load_managed_library().1,
        "artist-album+disc-folders"
    );
    // flat has no album folder: no multi-disc picker, plain id.
    rt.frame(0.0);
    click_key(&mut rt, "managed-template");
    rt.settle_all();
    rt.frame(0.0);
    click_key(&mut rt, "managed-template-opt-flat");
    assert_eq!(rt.state.managed_template, "flat");
    rt.frame(0.0);
    assert!(rt.find("managed-multidisc").is_none());
}

/// Old config values load unchanged; impossible ones are migrated on load.
#[test]
fn stored_managed_template_is_migrated_on_load() {
    let _config_guard = config::use_test_config_dir();
    for (stored, loaded) in [
        ("artist-year-album", "artist-year-album"),
        ("artist-album+disc-folders", "artist-album+disc-folders"),
        ("flat+disc-folders", "flat"),
        ("removed-preset", "artist-album"),
    ] {
        config::save_managed_library(None, stored, "copy");
        assert_eq!(
            State::new(PlayerHandle::offline()).managed_template,
            loaded,
            "{stored}"
        );
    }
}

/// Toggling the strategy to Move commits it to state and persists `"move"`.
#[test]
fn toggling_strategy_persists() {
    // The toggle writes config (to this test thread's own config dir, never
    // the user's real settings).
    let _config_guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::MusicData;
    // Tall enough that the Copy/Move row (below the Multi-disc albums picker,
    // the Listening History card, and the Metadata card) is inside the viewport,
    // so a click only lands on a visible control.
    let mut rt = Runtime::new(s, view, (1100.0, 1800.0), env);
    rt.frame(0.0);
    click_key(&mut rt, "managed-move");
    assert_eq!(
        rt.state.managed_strategy,
        Strategy::Move,
        "clicking Move selects the move strategy"
    );
    assert_eq!(
        config::load_managed_library().2,
        "move",
        "and persists the strategy to config"
    );
}

// ── Managed-library organize flow (Task 1: phases, modal, menu entry) ─────

/// Open the add-source menu on the Music Data tab and settle its enter
/// transition, so its rows (including "Add music…") are mounted + hit-testable.
fn open_add_source(dest: Option<PathBuf>) -> Runtime<State> {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::MusicData;
    s.managed_dest = dest;
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    click_key(&mut rt, "add-source");
    rt.settle_all();
    rt.frame(0.0);
    rt
}

/// A tiny plan literal (no filesystem) for exercising the modal phases.
fn sample_plan() -> organize::OrganizePlan {
    organize::OrganizePlan {
        dest_root: testdata_dir(),
        entries: vec![
            organize::PlanEntry::new(
                PathBuf::from("a.flac"),
                testdata_dir().join("A/a.flac"),
                organize::Action::Copy,
                organize::EntryKind::Audio,
            ),
            organize::PlanEntry::new(
                PathBuf::from("b.flac"),
                testdata_dir().join("B/b.flac"),
                organize::Action::SkipDuplicate,
                organize::EntryKind::Audio,
            ),
        ],
        ..Default::default()
    }
}

/// Build a frame with the organize modal in a given phase, settled so its
/// controls are present + hit-testable.
fn organize_frame(phase: OrganizePhase) -> Runtime<State> {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = State::new(PlayerHandle::offline());
    s.organize = Some(phase);
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    rt
}

/// [`organize_frame`] in `locale` (the caller holds `config::use_test_locale`).
fn organize_frame_in(phase: OrganizePhase, locale: &str) -> Runtime<State> {
    apply_locale(locale);
    organize_frame(phase)
}

/// Without a managed destination, the "Add music…" entry is present but a
/// disabled hint, not focusable, so the organize flow can't start.
#[test]
fn add_music_item_hint_when_no_destination() {
    let rt = open_add_source(None);
    assert!(
        rt.find("add-source-opt-organize").is_some(),
        "the Add music… entry renders in the menu"
    );
    assert!(
        !el_info(&rt, "add-source-opt-organize").focusable,
        "without a destination it is a disabled hint (not focusable)"
    );
}

/// With a managed destination set, the "Add music…" entry becomes a focusable
/// option that can start the organize flow.
#[test]
fn add_music_item_enabled_with_destination() {
    let rt = open_add_source(Some(testdata_dir()));
    assert!(
        el_info(&rt, "add-source-opt-organize").focusable,
        "a configured destination makes Add music… focusable"
    );
}

/// The organize modal renders the right keyed controls for each phase.
#[test]
fn organize_overlay_renders_each_phase() {
    let _locale = config::use_test_locale("en");
    // Confirm: title/summary + the Confirm and Cancel buttons.
    let rt = organize_frame(OrganizePhase::confirm(sample_plan(), "artist-album"));
    for k in ["organize-confirm", "organize-confirm-go", "organize-cancel"] {
        assert!(rt.find(k).is_some(), "Confirm phase renders {k}");
    }

    // Applying: the progress line.
    let rt = organize_frame(OrganizePhase::Applying {
        done: 3,
        total: 10,
        current: "a.flac".to_string(),
    });
    assert!(
        rt.find("organize-progress").is_some(),
        "Applying phase renders the progress line"
    );

    // Done: the summary + Close button.
    let rt = organize_frame(OrganizePhase::done(organize::Summary {
        copied: 2,
        skipped: 1,
        ..Default::default()
    }));
    for k in ["organize-done", "organize-close"] {
        assert!(rt.find(k).is_some(), "Done phase renders {k}");
    }
    apply_locale("en");
}

/// Confirm shows the audio + side-file counts, the folder-inferred disc
/// warning, and the albums whose side files stay behind (with the reason, a
/// few file names and an "and N more" tail); Done reports pruned folders.
#[test]
fn organize_modal_shows_side_files_left_albums_and_pruned_folders() {
    let _locale = config::use_test_locale("en");
    let mut plan = sample_plan();
    plan.entries.push(organize::PlanEntry::new(
        PathBuf::from("A/a.log"),
        testdata_dir().join("A/a.log"),
        organize::Action::Copy,
        organize::EntryKind::SideFile,
    ));
    plan.folder_inferred_discs = vec![PathBuf::from("S/Box"), PathBuf::from("S/Set")];
    let rt = organize_frame(OrganizePhase::confirm(plan, "artist-album"));
    assert_eq!(
        el_info(&rt, "organize-confirm-files").text.as_deref(),
        Some("2 audio files + 1 side file")
    );
    assert_eq!(
        el_info(&rt, "organize-disc-warning").text.as_deref(),
        Some(
            "2 albums take their disc numbers only from folder names; the one-folder \
                 layout will lose them. Choose Disc sub-folders."
        )
    );
    assert!(rt.find("organize-left").is_none(), "nothing left: no list");

    let left = |i: usize, reason| organize_job::LeftAlbum {
        folder: format!("Album {i}"),
        reason,
        files: i + 1,
        names: vec!["a.log".into(), "cover.jpg".into()],
    };
    let mut summary = organize_job::summarize(&sample_plan(), "artist-album");
    summary.left = vec![
        left(0, organize::SideFilesLeft::SharedAlbumRoot),
        left(1, organize::SideFilesLeft::NoAlbumFolder),
        left(2, organize::SideFilesLeft::AtSourceRoot),
        left(3, organize::SideFilesLeft::NoSourceRoot),
        left(4, organize::SideFilesLeft::AudioConflict),
        left(5, organize::SideFilesLeft::SharedAlbumRoot),
        left(6, organize::SideFilesLeft::SharedAlbumRoot),
    ];
    let rt = organize_frame(OrganizePhase::Confirm {
        plan: sample_plan(),
        summary,
    });
    assert!(rt.find("organize-disc-warning").is_none(), "no warning");
    let row = |k: &str| el_info(&rt, k).text;
    assert_eq!(
        row("organize-left-0").as_deref(),
        Some("Album 0: 1 file (folder shared with another album)")
    );
    assert_eq!(
        row("organize-left-0-names").as_deref(),
        Some("a.log, cover.jpg")
    );
    assert_eq!(
        row("organize-left-1").as_deref(),
        Some("Album 1: 2 files (the layout has no album folder)")
    );
    assert_eq!(
        row("organize-left-2").as_deref(),
        Some("Album 2: 3 files (loose in the chosen folder)")
    );
    assert_eq!(
        row("organize-left-3").as_deref(),
        Some("Album 3: 4 files (outside the chosen folder)")
    );
    assert_eq!(
        row("organize-left-4").as_deref(),
        Some("Album 4: 5 files (its audio conflicts with files already there)")
    );
    assert!(
        rt.find("organize-left-5").is_none(),
        "only the first 5 rows"
    );
    assert_eq!(row("organize-left-more").as_deref(), Some("and 2 more"));

    let rt = organize_frame(OrganizePhase::done(organize::Summary {
        moved: 3,
        pruned_dirs: 2,
        ..Default::default()
    }));
    assert_eq!(
        el_info(&rt, "organize-pruned").text.as_deref(),
        Some("2 emptied folders removed")
    );
    let rt = organize_frame(OrganizePhase::done(organize::Summary::default()));
    assert!(
        rt.find("organize-pruned").is_none(),
        "nothing pruned: no line"
    );
}

/// Albums left in place for a partial selection or split album folders read
/// their own reason, not the generic "kept in place" fallback.
#[test]
fn organize_left_reasons_for_partial_selection_and_split_folders_are_dedicated() {
    let _locale = config::use_test_locale("en");
    let left = |i: usize, reason| organize_job::LeftAlbum {
        folder: format!("Album {i}"),
        reason,
        files: 2,
        names: vec![],
    };
    let mut summary = organize_job::summarize(&sample_plan(), "artist-album");
    summary.left = vec![
        left(0, organize::SideFilesLeft::PartialSelection),
        left(1, organize::SideFilesLeft::SplitAlbumFolders),
    ];
    let rt = organize_frame(OrganizePhase::Confirm {
        plan: sample_plan(),
        summary,
    });
    let row = |k: &str| el_info(&rt, k).text;
    assert_eq!(
        row("organize-left-0").as_deref(),
        Some(
            "Album 0: 2 files (only some of this album's files were picked, so its side files stay)"
        )
    );
    assert_eq!(
        row("organize-left-1").as_deref(),
        Some(
            "Album 1: 2 files (its tracks go to more than one album folder, so its side files stay)"
        )
    );
}

/// The Confirm modal says how many cue sheets will move unchanged, and shows
/// nothing when every cue was rewritten (or there is none).
#[test]
fn organize_confirm_notes_cues_that_move_unchanged() {
    let _locale = config::use_test_locale("en");
    let mut plan = sample_plan();
    let rt = organize_frame(OrganizePhase::confirm(plan.clone(), "artist-album"));
    assert!(
        rt.find("organize-cues-unchanged").is_none(),
        "none: no line"
    );
    plan.cues_not_rewritten = vec![(
        PathBuf::from("A/a.cue"),
        organize::CueNotRewritten::UnsupportedEncoding,
    )];
    let rt = organize_frame(OrganizePhase::confirm(plan.clone(), "artist-album"));
    assert_eq!(
        el_info(&rt, "organize-cues-unchanged").text.as_deref(),
        Some("1 cue sheet will move unchanged (its FILE lines don't match the moved tracks)")
    );
    plan.cues_not_rewritten.push((
        PathBuf::from("B/b.cue"),
        organize::CueNotRewritten::Unreadable,
    ));
    let rt = organize_frame(OrganizePhase::confirm(plan, "artist-album"));
    assert_eq!(
        el_info(&rt, "organize-cues-unchanged").text.as_deref(),
        Some("2 cue sheets will move unchanged (their FILE lines don't match the moved tracks)")
    );
}

/// A layout without Disc sub-folders (`flat`) still loses folder-inferred disc
/// numbers, so the warning there suggests tagging or an album layout instead.
#[test]
fn organize_disc_warning_for_a_layout_without_disc_folders() {
    let _locale = config::use_test_locale("en");
    let mut plan = sample_plan();
    plan.folder_inferred_discs = vec![PathBuf::from("S/Box")];
    let rt = organize_frame(OrganizePhase::confirm(plan, "flat"));
    assert_eq!(
        el_info(&rt, "organize-disc-warning").text.as_deref(),
        Some(
            "1 album takes its disc numbers only from folder names, which this \
                 layout will lose. Tag the discs, or pick an album layout with Disc \
                 sub-folders."
        )
    );
}

/// Done lists the first few failed files (name + error) and counts the rest.
#[test]
fn organize_done_lists_the_first_failures() {
    let _locale = config::use_test_locale("en");
    let failed = (0..7)
        .map(|i| (PathBuf::from(format!("in/{i}.flac")), format!("denied {i}")))
        .collect();
    let rt = organize_frame(OrganizePhase::done(organize::Summary {
        copied: 1,
        failed,
        ..Default::default()
    }));
    let row = |k: &str| el_info(&rt, k).text;
    assert_eq!(
        row("organize-failed-title").as_deref(),
        Some("Not organized")
    );
    assert_eq!(
        row("organize-failed-0").as_deref(),
        Some("0.flac: denied 0")
    );
    assert_eq!(
        row("organize-failed-4").as_deref(),
        Some("4.flac: denied 4")
    );
    assert!(rt.find("organize-failed-5").is_none(), "only the first 5");
    assert_eq!(row("organize-failed-more").as_deref(), Some("and 2 more"));
    let rt = organize_frame(OrganizePhase::done(organize::Summary::default()));
    assert!(rt.find("organize-failed").is_none(), "no failures: no list");
}

/// Counted organize strings agree with their count: singular in English,
/// one/few/other in Czech.
#[test]
fn organize_counts_use_the_locales_plural_forms() {
    let _locale = config::use_test_locale("en");
    let mut summary = organize_job::summarize(&sample_plan(), "artist-album");
    summary.audio = 1;
    summary.side = 1;
    summary.folder_inferred = 1;
    summary.disc_folders_available = true;
    summary.left = vec![organize_job::LeftAlbum {
        folder: "Album 0".into(),
        reason: organize::SideFilesLeft::SharedAlbumRoot,
        files: 1,
        names: vec![],
    }];
    let rt = organize_frame(OrganizePhase::Confirm {
        plan: sample_plan(),
        summary,
    });
    let text = |rt: &Runtime<State>, k: &str| el_info(rt, k).text;
    assert_eq!(
        text(&rt, "organize-confirm-files").as_deref(),
        Some("1 audio file + 1 side file")
    );
    assert_eq!(
        text(&rt, "organize-left-0").as_deref(),
        Some("Album 0: 1 file (folder shared with another album)")
    );
    assert_eq!(
        text(&rt, "organize-disc-warning").as_deref(),
        Some(
            "1 album takes its disc numbers only from folder names; the one-folder \
                 layout will lose them. Choose Disc sub-folders."
        )
    );
    let failed = (0..6)
        .map(|i| (PathBuf::from(format!("{i}.flac")), "x".to_string()))
        .collect();
    let rt = organize_frame(OrganizePhase::done(organize::Summary {
        copied: 1,
        pruned_dirs: 1,
        failed,
        ..Default::default()
    }));
    assert_eq!(
        text(&rt, "organize-pruned").as_deref(),
        Some("1 emptied folder removed")
    );
    assert_eq!(
        text(&rt, "organize-failed-more").as_deref(),
        Some("and 1 more")
    );
    assert_eq!(
        text(&rt, "organize-done").as_deref(),
        Some("1 copied, 0 moved, 0 skipped, 6 failed")
    );

    summary_counts_read_as_plurals(&text);
    for (n, want) in [
        (1, "Odstraněna 1 prázdná složka"),
        (3, "Odstraněny 3 prázdné složky"),
        (5, "Odstraněno 5 prázdných složek"),
    ] {
        let rt = organize_frame_in(
            OrganizePhase::done(organize::Summary {
                pruned_dirs: n,
                ..Default::default()
            }),
            "cs",
        );
        assert_eq!(
            text(&rt, "organize-pruned").as_deref(),
            Some(want),
            "cs {n}"
        );
    }
    apply_locale("en");
}

/// The Confirm modal's action tally uses each locale's plural forms
/// ("1 duplicate", not "1 duplicates"). The caller holds the locale lock.
fn summary_counts_read_as_plurals(text: &dyn Fn(&Runtime<State>, &str) -> Option<String>) {
    for (dup, conflict, want) in [
        (1, 1, "0 to copy, 0 to move, 1 duplicate, 1 conflict"),
        (2, 3, "0 to copy, 0 to move, 2 duplicates, 3 conflicts"),
    ] {
        let mut summary = organize_job::summarize(&sample_plan(), "artist-album");
        (summary.copy, summary.moved, summary.dup, summary.conflict) = (0, 0, dup, conflict);
        let rt = organize_frame(OrganizePhase::Confirm {
            plan: sample_plan(),
            summary,
        });
        assert_eq!(text(&rt, "organize-confirm-actions").as_deref(), Some(want));
    }
}

/// Confirming the plan advances the flow from Confirm to Applying (pressing
/// the Confirm button drives `organize_confirm`).
#[test]
fn confirm_advances_to_applying() {
    let _locale = config::use_test_locale("en");
    let mut rt = organize_frame(OrganizePhase::confirm(sample_plan(), "artist-album"));
    click_key(&mut rt, "organize-confirm-go");
    assert!(
        matches!(rt.state.organize, Some(OrganizePhase::Applying { .. })),
        "Confirm → Applying on confirm"
    );
    apply_locale("en");
}

/// Closing a finished run dismisses the modal (clears `State::organize`).
#[test]
fn dismiss_clears() {
    let _locale = config::use_test_locale("en");
    let mut rt = organize_frame(OrganizePhase::done(organize::Summary::default()));
    click_key(&mut rt, "organize-close");
    assert!(
        rt.state.organize.is_none(),
        "Close dismisses the organize modal"
    );
    apply_locale("en");
}

/// Architecture: `views::dropdown` is the ONE way to build a dropdown. No view
/// may fall back to rune's native picker (`PopupMenu::picker`), which draws an
/// OS-styled menu that clashes with the app's look. Native `popup_menu`
/// CONTEXT menus (library/queue right-click) are a different control and stay
/// allowed, this bans only the picker/select constructor. New pickers go
/// through `dropdown::trigger` + `dropdown::panel`.
#[test]
fn dropdowns_only_use_the_shared_component() {
    let views_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/views");
    let mut offenders = Vec::new();
    for entry in std::fs::read_dir(&views_dir).expect("read views dir") {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let src = std::fs::read_to_string(&path).expect("read view source");
        for (i, line) in src.lines().enumerate() {
            // Only code, not doc/comments that may name the banned API.
            let code = line.split("//").next().unwrap_or("");
            if code.contains("PopupMenu::picker") || code.contains(".picker(") {
                offenders.push(format!("{name}:{} {}", i + 1, line.trim()));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "[ADR 0007: docs/adr/0007-overlays-use-shared-themed-components.md] dropdowns must use \
         views::dropdown, not rune's native PopupMenu::picker:\n{}",
        offenders.join("\n")
    );
}

/// Architecture: `views::track_row` is the ONE track-row component. Every track list
/// (Tracks, Genre, Album, Artist, Playlist) builds its rows + header with it, so they
/// look and behave identically and the Spotify-style ⋯ menu lives in one place. This
/// scans every other view for drift: a second row/header BUILDER function, the retired
/// `detail_track_row`/`detail_track_header`, or a hand-built `album-track-` row key (the
/// shared row owns its own keys). Callers that want position-stable keys (the playlist's
/// duplicate-track entries) re-`.key(..)` the shared row's output instead.
#[test]
fn track_rows_only_use_the_shared_component() {
    let views_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/views");
    let mut offenders = Vec::new();
    for entry in std::fs::read_dir(&views_dir).expect("read views dir") {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        // The shared component itself is the ONE place these live.
        if name == "track_row.rs" {
            continue;
        }
        let src = std::fs::read_to_string(&path).expect("read view source");
        for (i, line) in src.lines().enumerate() {
            // Only code, not doc/comments that may legitimately name the retired API.
            let code = line.split("//").next().unwrap_or("");
            let mut flag =
                |why: &str| offenders.push(format!("{name}:{} ({why}) {}", i + 1, line.trim()));
            // A second row/header BUILDER function (the shared ones live in track_row.rs).
            // Match the DEFINITION name after `fn `, not a `track_row(..)`/
            // `track_header_row(..)` call (which has no `fn ` before it).
            if let Some(rest) = code.split("fn ").nth(1) {
                let fn_name: String = rest
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                if fn_name.contains("track_row") || fn_name.contains("track_header") {
                    flag("defines a bespoke track-row builder; reuse views::track_row");
                }
            }
            // The retired row's dead names must never reappear.
            if code.contains("detail_track_row") || code.contains("detail_track_header") {
                flag("names the retired detail_track_row/header; reuse views::track_row");
            }
            // The old hand-built album-detail row key; the shared row owns its keys now.
            if code.contains("album-track-") {
                flag("hand-keys an album-track- row; reuse views::track_row");
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "[ADR 0008: docs/adr/0008-one-unified-track-row.md] every track list must build rows with \
         views::track_row (one shared component):\n{}",
        offenders.join("\n")
    );
}

/// Architecture: the view layer must express spacing, corner radius, and type
/// through the `ui::{space, radius, type_}` design tokens, never bare pixel or
/// `TextStyle` literals, so the 4pt grid and the type scale stay consistent app
/// wide (and a density mode could rescale them from one place). This scans every
/// view for `.gap/.padding/.px../.radius(<number>)` and `.font(<not type_>)`. A
/// spacing/radius argument that *references* a token is allowed, so a deliberate
/// composed value like `.pl(space::SM + ICON + space::SM)` (aligning under an
/// icon) still passes, it is token-anchored, not a magic number.
#[test]
fn views_use_design_tokens_for_spacing_radius_and_type() {
    let views_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/views");
    const SPACING: &[&str] = &["gap", "padding", "px", "py", "pt", "pb", "pl", "pr"];
    // The argument text of the first `.method(` on `code` at/after `from`, read
    // up to the first `)` (these builder calls take a single simple argument).
    fn first_arg<'a>(code: &'a str, needle: &str) -> Option<&'a str> {
        let at = code.find(needle)? + needle.len();
        Some(code[at..].split(')').next().unwrap_or("").trim())
    }
    fn starts_with_digit(arg: &str) -> bool {
        arg.chars().next().is_some_and(|c| c.is_ascii_digit())
    }
    let mut offenders = Vec::new();
    for entry in std::fs::read_dir(&views_dir).expect("read views dir") {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let src = std::fs::read_to_string(&path).expect("read view source");
        for (i, line) in src.lines().enumerate() {
            // Code only, so a doc comment naming a method is never flagged.
            let code = line.split("//").next().unwrap_or("");
            let mut flag =
                |why: &str| offenders.push(format!("{name}:{} ({why}) {}", i + 1, line.trim()));
            // Spacing + radius: a bare numeric literal with no token reference.
            for m in SPACING {
                if let Some(arg) = first_arg(code, &format!(".{m}("))
                    && starts_with_digit(arg)
                    && !arg.contains("space::")
                {
                    flag("spacing is a pixel literal; use a ui::space token");
                }
            }
            if let Some(arg) = first_arg(code, ".radius(")
                && starts_with_digit(arg)
                && !arg.contains("radius::")
            {
                flag("radius is a pixel literal; use a ui::radius token");
            }
            // Type: `.font(..)` must reference a `type_` token, not a raw size
            // or a bare `TextStyle`. `.contains` (not `.starts_with`) so a
            // conditional like `if .. { type_::A } else { type_::B }` passes.
            if let Some(arg) = first_arg(code, ".font(")
                && !arg.contains("type_::")
            {
                flag("font is not a ui::type_ token");
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "[ADR 0009: docs/adr/0009-views-use-design-tokens.md] views must use \
             ui::{{space, radius, type_}} design tokens, not pixel/TextStyle literals (keeps the \
             4pt grid + type scale consistent):\n{}",
        offenders.join("\n")
    );
}

/// A slider shows the horizontal-drag cursor only while it is actually being
/// dragged, hovering keeps the plain cursor, so the change reads as "you are
/// dragging" rather than a persistent hint.
#[test]
fn slider_shows_a_drag_cursor_only_while_dragging() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    s.volume = 0.5;
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    let (x, y) = rt.find("volume").expect("the volume slider renders");
    // Hover: plain cursor.
    rt.pointer_move(x, y);
    rt.frame(0.0);
    assert_eq!(
        rt.cursor(),
        Cursor::Default,
        "hovering the slider keeps the default cursor"
    );
    // Press + move = a drag: the horizontal-resize cursor appears.
    rt.pointer_down(x, y);
    rt.pointer_move(x + 12.0, y);
    rt.frame(0.0);
    assert_eq!(rt.state.dragging_slider.as_deref(), Some("volume"));
    assert_eq!(
        rt.cursor(),
        Cursor::ResizeColumn,
        "dragging the slider shows the horizontal-drag cursor"
    );
    // Release clears the drag state.
    rt.pointer_up(x + 12.0, y);
    rt.frame(0.0);
    assert_eq!(rt.state.dragging_slider, None);
}

/// Dragging the seek bar scrubs a live preview (knob + elapsed time follow the
/// pointer) without seeking on every move, then commits one Seek on release.
#[test]
fn dragging_the_seek_bar_scrubs_then_commits_on_release() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    s.duration_secs = 100.0;
    s.position_secs = 10.0;
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    let (x, y) = rt.find("seek").expect("the seek slider renders");
    // Drag toward the right: a scrub preview appears and moves forward, with
    // no seek committed mid-drag.
    rt.pointer_down(x, y);
    rt.pointer_move(x + 40.0, y);
    rt.frame(0.0);
    let scrub = rt
        .state
        .scrub_secs
        .expect("dragging previews a scrub position");
    assert!(scrub > 10.0, "scrubbed forward from 10s, got {scrub}");
    // Release commits the seek (sent to the host) and HOLDS that target as the
    // preview, it is not cleared here, so the knob can't flick back to the
    // stale position; `State::apply`'s `settle_scrub` clears it once playback
    // reaches the target (covered by `settle_scrub_holds_the_target...`).
    rt.pointer_up(x + 40.0, y);
    rt.frame(0.0);
    let held = rt
        .state
        .scrub_secs
        .expect("the committed target stays previewed until playback arrives");
    assert!(
        (held - scrub).abs() < 5.0,
        "held target ≈ the dropped position ({held} vs {scrub})"
    );
    assert_eq!(rt.state.dragging_slider, None, "the drag has ended");
}

/// Scrolling the wheel over the volume row nudges the volume, up (dy > 0)
/// louder, down quieter, the end-to-end path through `on_wheel` →
/// `wheel_volume_delta` → `set_volume`. Starts mid-range so both directions
/// move (the default 1.0 is already at the ceiling).
#[test]
fn scrolling_over_the_volume_row_changes_the_volume() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false; // the player panel (volume row) must render
    s.volume = 0.5;
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    let (x, y) = rt.find("volume-row").expect("the volume row renders");
    // Scroll up (dy > 0) → one 5% step louder.
    rt.wheel_event(WheelEvent::new(0.0, 10.0).at(x, y));
    rt.frame(0.0);
    assert!(
        (rt.state.volume - 0.55).abs() < 1e-6,
        "scroll up raised the volume, got {}",
        rt.state.volume
    );
    // Scroll down (dy < 0) → back to 0.5.
    rt.wheel_event(WheelEvent::new(0.0, -10.0).at(x, y));
    rt.frame(0.0);
    assert!(
        (rt.state.volume - 0.50).abs() < 1e-6,
        "scroll down lowered the volume, got {}",
        rt.state.volume
    );
}

// (The volume icon is a mute toggle driven by the command-based backend mute,
// #105, see `the_speaker_icon_sends_toggle_mute`. The old UI-side toggle test
// was dropped in the settings-refresh reconciliation.)

/// After a seek is committed (the user let go), the knob keeps previewing the
/// target until playback actually reaches it, so it doesn't flick to the stale
/// position and back. While still dragging, the live preview is always kept.
#[test]
fn settle_scrub_holds_the_target_until_playback_arrives() {
    // No scrub pending: nothing to hold.
    assert_eq!(settle_scrub(None, false, 10.0), None);
    // Released, seek in flight (playback far from target): keep previewing it.
    assert_eq!(settle_scrub(Some(50.0), false, 10.0), Some(50.0));
    // Playback has reached the target: stop previewing.
    assert_eq!(settle_scrub(Some(50.0), false, 50.2), None);
    // Still dragging: always keep the live preview, even at the target.
    assert_eq!(settle_scrub(Some(50.0), true, 50.0), Some(50.0));
}

/// A track change (next / prev / auto-advance) retires a held seek preview.
/// If the user drags the knob near the end of A and releases, `scrub_secs`
/// holds that position until playback converges. When B then advances in at
/// position 0, the held preview is stale (it points into A); dropping it lets
/// B's seek bar track from 0 instead of freezing at A's duration.
#[test]
fn a_track_change_drops_a_held_seek_preview() {
    let mut s = State::new(PlayerHandle::offline());
    s.now_playing_id = Some(1);
    s.scrub_secs = Some(180.0); // end of A; live playback hasn't reached it
    s.apply(&Event::Tick(soul_player_host::Tick {
        now_playing_id: Some(2), // B advances in
        position_secs: 0.0,
        duration_secs: Some(200.0),
        state: PlayState::Playing,
        shuffle: false,
        repeat: RepeatMode::Off,
        volume: 1.0,
        muted: false,
        analysis_pending: 0,
    }));
    assert_eq!(
        s.scrub_secs, None,
        "the stale preview from the previous track is dropped, not frozen onto B"
    );
    assert_eq!(s.now_playing_id, Some(2));
}

/// The track-change reset does not over-clear: an in-flight seek preview on
/// the SAME track is still held until playback converges (the settle path).
#[test]
fn a_held_seek_preview_survives_ticks_on_the_same_track() {
    let mut s = State::new(PlayerHandle::offline());
    s.now_playing_id = Some(1);
    s.scrub_secs = Some(180.0);
    s.apply(&Event::Tick(soul_player_host::Tick {
        now_playing_id: Some(1), // same track, playback far from the target
        position_secs: 10.0,
        duration_secs: Some(200.0),
        state: PlayState::Playing,
        shuffle: false,
        repeat: RepeatMode::Off,
        volume: 1.0,
        muted: false,
        analysis_pending: 0,
    }));
    assert_eq!(
        s.scrub_secs,
        Some(180.0),
        "the in-flight seek preview is held while still on the same track"
    );
}

#[test]
fn settings_route_shows_sources_section_and_add_button() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::MusicData;
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(
        rt.find("sources").is_some(),
        "Settings shows a Sources section"
    );
    assert!(rt.find("add-source").is_some(), "Sources offers Add Source");
    assert!(rt.find("rescan-sources").is_some(), "Sources offers Rescan");
}

#[test]
fn sidebar_resize_handle_present_and_collapses_to_a_rail() {
    // Expanded: the full sidebar and its always-present resize handle render,
    // and there is no collapsed rail.
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false; // explicit, don't depend on persisted config
    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    assert!(rt.find("sidebar").is_some(), "the full sidebar renders");
    assert!(
        rt.find("sidebar-resize").is_some(),
        "the resize handle is present"
    );
    assert!(
        rt.find("grabber").is_none(),
        "no collapsed-rail grabber while expanded"
    );

    // Collapsed: the handle itself becomes the thin rail (same key, so a drag
    // survives the swap); the full sidebar is gone and the grabber appears.
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = true;
    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    assert!(
        rt.find("sidebar-resize").is_some(),
        "the handle (now the rail) is present",
    );
    assert!(
        rt.find("grabber").is_some(),
        "collapsing shows the thin rail with its grabber"
    );
    assert!(
        rt.find("sidebar").is_none(),
        "the full sidebar is gone when collapsed"
    );
}

// ── Sidebar resize & collapsed-mode e2e, driven through the real pointer ──
// gestures and measured against the original Soul Audio Player's live
// `useCollapsibleSidebar` + `CollapsedSidebarStrip`. Parity asserted here
// (original → ours): width range 240–480 default 288; collapse snap < 200 px;
// collapsed rail 12 px (`w-3`) with a 4×56 px grabber (`w-1 h-14`), centred;
// `cursor-ew-resize` on both the handle and the rail; and a collapse that
// preserves the expanded width (the original never overwrites `sidebar-width`
// on snap, so re-opening restores it).
//
// Two intentional divergences, documented so a future reader doesn't "fix"
// them into regressions: (1) ours resizes by pointer *delta*
// (`width_at_press + dx`) rather than the original's absolute
// `width = clientX`, so grabbing the handle never jumps the edge to the
// cursor; (2) there is no 20 px re-open hysteresis, we re-open the instant
// the drag target clears 200 px where the original waits for 220 px.
//
// Every drag deliberately stops at `Phase::Move` and never calls
// `pointer_up`: `config::save_sidebar` only fires on release, so no test
// here writes the user's real `config.toml`.

/// A framed headless runtime whose sidebar starts at an explicit geometry,
/// overriding whatever the user's persisted `config.toml` holds so the test
/// is deterministic (as the other sidebar tests do). One frame is pumped so
/// `find`/`presented` have layout.
fn sidebar_rt(width: f32, collapsed: bool) -> Runtime<State> {
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_width = width;
    s.sidebar_collapsed = collapsed;
    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    rt
}

#[test]
fn expanded_sidebar_draws_at_its_configured_width() {
    // The old app applies the width via an inline `style={{ width }}`; ours
    // binds `.w(s.sidebar_width)`. Prove a non-default 360 px reaches the
    // drawn element (not merely the state), and that the right edge offers
    // the resize handle's `cursor-ew-resize`.
    let mut rt = sidebar_rt(360.0, false);
    let drawn = rt.presented("sidebar").expect("sidebar renders").0;
    assert!(
        (drawn[2] - 360.0).abs() < 0.5,
        "the sidebar draws at its configured width, got {}",
        drawn[2]
    );
    let (hx, hy) = rt.find("sidebar-resize").expect("handle present");
    rt.pointer_move(hx, hy);
    rt.frame(0.0);
    assert_eq!(
        rt.cursor(),
        Cursor::ResizeColumn,
        "the right-edge handle shows the resize cursor"
    );
}

#[test]
fn dragging_the_handle_resizes_within_the_min_max_range() {
    // One captured drag with several moves, the e2e twin of the pure
    // `resize_to` unit test. `Drag::data` caches 288 at press; each move's
    // `dx` is travel from the press point.
    let mut rt = sidebar_rt(DEFAULT_WIDTH, false);
    let (hx, hy) = rt.find("sidebar-resize").expect("handle present");
    rt.pointer_move(hx, hy);
    rt.pointer_down(hx, hy);
    // Pointer events dispatch on the next `frame`, so each move is applied by
    // the `frame` that follows it. `Drag::data` (288, cached at press) and the
    // press origin both persist across the gesture, so every `dx` below is
    // travel from the original press point.
    // Out by 100 → 388, inside the range.
    rt.pointer_move(hx + 100.0, hy);
    rt.frame(0.0);
    assert_eq!(
        rt.state.sidebar_width, 388.0,
        "drag-out widens by the pointer travel"
    );
    // Keep pulling out hard → clamps at MAX, never wider.
    rt.pointer_move(hx + 400.0, hy);
    rt.frame(0.0);
    assert_eq!(rt.state.sidebar_width, MAX_WIDTH, "clamps to the max width");
    // Back in, but still above the collapse threshold (288 - 60 = 228) →
    // clamps up to MIN rather than collapsing.
    rt.pointer_move(hx - 60.0, hy);
    rt.frame(0.0);
    assert_eq!(rt.state.sidebar_width, MIN_WIDTH, "clamps to the min width");
    assert!(
        !rt.state.sidebar_collapsed,
        "stays expanded while above the threshold"
    );
}

#[test]
fn dragging_the_handle_below_the_threshold_collapses_to_the_rail() {
    let mut rt = sidebar_rt(DEFAULT_WIDTH, false);
    let (hx, hy) = rt.find("sidebar-resize").expect("handle present");
    rt.pointer_move(hx, hy);
    rt.pointer_down(hx, hy);
    // 288 - 150 = 138 < 200 → snap collapsed (applied on the next frame).
    rt.pointer_move(hx - 150.0, hy);
    rt.frame(0.0);
    assert!(
        rt.state.sidebar_collapsed,
        "dragging below the 200 px threshold snaps collapsed"
    );
    assert_eq!(
        rt.state.sidebar_width, DEFAULT_WIDTH,
        "a collapse preserves the expanded width for re-opening"
    );
    rt.frame(0.0);
    assert!(
        rt.find("grabber").is_some(),
        "the thin rail (with its grabber) replaces the full sidebar"
    );
    assert!(rt.find("sidebar").is_none(), "the full sidebar is gone");
    assert!(
        rt.find("sidebar-resize").is_some(),
        "the handle (now the rail) stays, so one gesture drags back out"
    );
}

#[test]
fn dragging_out_from_the_collapsed_rail_reopens_the_sidebar() {
    let mut rt = sidebar_rt(DEFAULT_WIDTH, true);
    let (hx, hy) = rt
        .find("sidebar-resize")
        .expect("handle present beside the rail");
    rt.pointer_move(hx, hy);
    // Phase::Down caches the rail width (STRIP_WIDTH) as the drag origin.
    rt.pointer_down(hx, hy);
    // 12 + 250 = 262 ≥ 200 → re-opens to the dragged width (next frame).
    rt.pointer_move(hx + 250.0, hy);
    rt.frame(0.0);
    assert!(
        !rt.state.sidebar_collapsed,
        "dragging out past the threshold re-opens the sidebar"
    );
    assert_eq!(
        rt.state.sidebar_width,
        STRIP_WIDTH + 250.0,
        "re-opens to the dragged width"
    );
    rt.frame(0.0);
    assert!(rt.find("sidebar").is_some(), "the full sidebar is back");
    assert!(
        rt.find("grabber").is_none(),
        "the collapsed rail (its grabber) is gone"
    );
}

/// Dragging the collapsed rail out LIVE-follows the cursor, the sidebar keeps
/// widening as the pointer moves, across the rail→sidebar swap, instead of
/// jumping only on release. This is the fix: the rail *is* the resize handle
/// (same key), so its drag survives the expand.
#[test]
fn dragging_out_from_the_collapsed_rail_live_follows_the_cursor() {
    let mut rt = sidebar_rt(DEFAULT_WIDTH, true);
    let (hx, hy) = rt.find("sidebar-resize").expect("the collapsed rail");
    rt.pointer_move(hx, hy);
    rt.pointer_down(hx, hy); // Down caches STRIP_WIDTH as the drag origin
    // Past the threshold: expands live during the drag (not on release).
    rt.pointer_move(hx + 250.0, hy);
    rt.frame(0.0);
    assert!(
        !rt.state.sidebar_collapsed,
        "expands live mid-drag, not on release"
    );
    assert_eq!(rt.state.sidebar_width, STRIP_WIDTH + 250.0);
    // Keep dragging: the width MUST keep following after the rail became the
    // full sidebar (the drag persisted because the handle kept its key).
    rt.pointer_move(hx + 300.0, hy);
    rt.frame(0.0);
    assert_eq!(
        rt.state.sidebar_width,
        (STRIP_WIDTH + 300.0).clamp(MIN_WIDTH, MAX_WIDTH),
        "the sidebar keeps following the cursor after it expands"
    );
    rt.pointer_up(hx + 300.0, hy);
    rt.frame(0.0);
    assert!(!rt.state.sidebar_collapsed, "stays open on release");
}

#[test]
fn collapsed_rail_is_a_thin_strip_with_a_centered_grabber() {
    let mut rt = sidebar_rt(DEFAULT_WIDTH, true);
    // The rail is the old app's `w-3` (12 px) CollapsedSidebarStrip, now the
    // resize handle itself, so dragging it live-resizes.
    let rail = rt.presented("sidebar-resize").expect("rail renders").0;
    assert!(
        (rail[2] - STRIP_WIDTH).abs() < 0.5,
        "the collapsed rail is a 12 px strip, got {}",
        rail[2]
    );
    // Its grabber pill is the old app's `w-1 h-14` → 4 × 56 px.
    let pill = rt.presented("grabber").expect("grabber renders").0;
    assert!(
        (pill[2] - 4.0).abs() < 0.5,
        "the grabber is 4 px wide, got {}",
        pill[2]
    );
    assert!(
        (pill[3] - 56.0).abs() < 0.5,
        "the grabber is 56 px tall, got {}",
        pill[3]
    );
    // Centred within the rail on BOTH axes (horizontal and vertical).
    let (rail_cx, rail_cy) = rt.find("sidebar-resize").unwrap();
    let (pill_cx, pill_cy) = rt.find("grabber").unwrap();
    assert!(
        (pill_cx - rail_cx).abs() < 0.5,
        "the grabber is centred horizontally in the rail"
    );
    assert!(
        (pill_cy - rail_cy).abs() < 1.0,
        "the grabber is centred vertically in the rail (not pinned to the top)"
    );
    // The rail itself offers the resize cursor (old app's `cursor-ew-resize`),
    // sampled above the pill so the pointer is over bare rail.
    rt.pointer_move(rail_cx, 120.0);
    rt.frame(0.0);
    assert_eq!(
        rt.cursor(),
        Cursor::ResizeColumn,
        "the collapsed rail shows the resize cursor"
    );
}

#[test]
fn sources_list_renders_a_watched_folder_with_remove() {
    let dir = testdata_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(std::slice::from_ref(&dir), &[]);
    s.settings_tab = SettingsTab::MusicData;
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(rt.find("source-0").is_some(), "the watched folder renders");
    assert!(rt.find("remove-0").is_some(), "with a remove control");
}

#[test]
fn unavailable_folder_shows_offline_badge() {
    let missing = testdata_dir().join("does-not-exist");
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(
        std::slice::from_ref(&missing),
        std::slice::from_ref(&missing),
    );
    s.settings_tab = SettingsTab::MusicData;
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(
        rt.find("offline-0").is_some(),
        "an unavailable source shows the offline badge"
    );
}

/// A rich source row surfaces the source's FULL path (under its name) and a
/// per-source track-count label, not just the basename.
#[test]
fn source_row_shows_full_path_and_track_count() {
    let dir = testdata_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(std::slice::from_ref(&dir), &[]);
    s.settings_tab = SettingsTab::MusicData;
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(rt.find("source-0").is_some(), "the source row renders");
    // The FULL path string appears in some element's text (not just basename).
    let full = dir.to_str().unwrap();
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.text.as_deref() == Some(full)),
        "the full source path is shown somewhere in the row"
    );
    // A track-count label is rendered. Assert by KEY (not the localized text),
    // so a sibling test flipping the global locale can't flake this.
    assert!(rt.find("count-0").is_some(), "a track-count label is shown");
}

/// GAP B: a LOCAL source that is mid-scan shows its OWN "Scanning…" line with the running
/// count, not just the single global title-bar widget.
#[test]
fn a_scanning_local_source_shows_its_own_progress_line() {
    let dir = testdata_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(std::slice::from_ref(&dir), &[]);
    s.settings_tab = SettingsTab::MusicData;
    // Mark the one local source mid-scan with a determinate aggregate count.
    s.scanning_sources = vec![s.sources[0].path.clone()];
    s.scan_progress = Some(ScanProgress {
        phase: soul_player_host::ScanPhase::Extracting,
        done: 5,
        total: 20,
    });
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(
        rt.find("source-scanning-0").is_some(),
        "a scanning local source renders its own Scanning line"
    );
    // The running done/total (5/20) shows on that line.
    assert!(
        rt.elements().iter().any(|e| e
            .text
            .as_deref()
            .is_some_and(|t| t.contains('5') && t.contains("20"))),
        "the Scanning line shows the running count"
    );
    // A source that is NOT scanning has no scanning line.
    let mut s2 = settings_state(std::slice::from_ref(&dir), &[]);
    s2.settings_tab = SettingsTab::MusicData;
    let mut rt2 = Runtime::new(s2, view, (1100.0, 720.0), env);
    rt2.frame(0.0);
    assert!(
        rt2.find("source-scanning-0").is_none(),
        "an idle source shows no Scanning line"
    );
}

/// When MORE than one local root scans at once (a rescan-all, or startup), the single
/// host-aggregated count is only truthful for whichever root it is currently on, so no
/// row paints it: every scanning row shows an indeterminate "Scanning…" instead of a
/// borrowed `done/total`. (With one root in flight the count IS that root's, so it shows,
/// covered by `a_scanning_local_source_shows_its_own_progress_line`.)
#[test]
fn concurrent_source_scans_stay_indeterminate() {
    let dir = testdata_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(std::slice::from_ref(&dir), &[]);
    s.settings_tab = SettingsTab::MusicData;
    // A second local source row, so TWO roots are scanning together.
    let second = PathBuf::from("D:\\Other Music");
    s.sources.push(SourceStatus {
        path: second.clone(),
        enabled: true,
        available: true,
        track_count: 0,
        kind: SourceKind::Local {
            path: second.clone(),
        },
        remote: None,
        index_skew: None,
    });
    s.scanning_sources = vec![s.sources[0].path.clone(), second];
    s.scan_progress = Some(ScanProgress {
        phase: soul_player_host::ScanPhase::Extracting,
        done: 5,
        total: 20,
    });
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    // Both roots render a Scanning line...
    assert!(
        rt.find("source-scanning-0").is_some(),
        "the first concurrent scan renders its Scanning line"
    );
    assert!(
        rt.find("source-scanning-1").is_some(),
        "the second concurrent scan renders its Scanning line"
    );
    // ...but with NO digits in either label: the shared 5/20 is withheld from both
    // rather than painted on a row it may not describe.
    let scan_labels: Vec<String> = rt
        .elements()
        .iter()
        .filter(|e| {
            e.key
                .as_deref()
                .is_some_and(|k| k.starts_with("source-scanning-label-"))
        })
        .filter_map(|e| e.text.clone())
        .collect();
    assert_eq!(scan_labels.len(), 2, "both scanning rows render a label");
    assert!(
        scan_labels
            .iter()
            .all(|t| !t.chars().any(|c| c.is_ascii_digit())),
        "concurrent scans stay indeterminate (no borrowed count): {scan_labels:?}"
    );
}

/// GAP A: a freshly added local source appears in the Sources card IMMEDIATELY (a
/// provisional count-0 row, marked scanning), before its background scan returns the
/// `WatchUpdate`. (`scan_in_background` is synchronous in tests, so the real bug, an
/// empty card during a long scan, only shows with a live `app_handle`; this asserts the
/// optimistic step that closes that gap, and that it never duplicates an existing root.)
#[test]
fn adding_a_local_source_shows_its_row_before_the_scan_returns() {
    let _g = config::use_test_config_dir();
    let mut s = settings_state(&[], &[]);
    assert!(s.sources.is_empty(), "no sources before the add");
    let new_root = PathBuf::from("D:\\Fresh Music");
    crate::add_local_source_optimistic(&mut s, &new_root);
    assert_eq!(s.sources.len(), 1, "the new source shows up right away");
    assert_eq!(
        s.sources[0].track_count, 0,
        "with a provisional count of 0 until the scan lands"
    );
    assert!(
        matches!(&s.sources[0].kind, SourceKind::Local { path } if path == &new_root),
        "as a local source at the added root"
    );
    assert!(
        s.scanning_sources.contains(&new_root),
        "and marked mid-scan so its row shows Scanning"
    );
    // Re-adding the same root is a no-op (no duplicate row).
    crate::add_local_source_optimistic(&mut s, &new_root);
    assert_eq!(
        s.sources.len(),
        1,
        "re-adding an existing root does not duplicate it"
    );
}

/// A completing `WatchUpdate` clears every per-source Scanning marker (the fresh
/// `s.sources` carries the real counts), so no row spins forever.
#[test]
fn a_completing_scan_clears_the_scanning_markers() {
    let dir = testdata_dir();
    let mut s = settings_state(std::slice::from_ref(&dir), &[]);
    s.scanning_sources = vec![s.sources[0].path.clone()];
    s.scan_progress = Some(ScanProgress {
        phase: soul_player_host::ScanPhase::Discovering,
        done: 0,
        total: 1,
    });
    let up = s
        .host
        .set_folders(std::slice::from_ref(&dir))
        .expect("a rescan WatchUpdate");
    crate::apply_watch(&mut s, up);
    assert!(
        s.scanning_sources.is_empty(),
        "the completing scan clears the Scanning markers"
    );
    assert!(s.scan_progress.is_none(), "and retires the global widget");
}

/// A scan that FAILS (never producing a `WatchUpdate`) must also clear every per-source
/// Scanning marker and the title-bar widget, and reconcile `s.sources` back to the host's
/// truth, so an optimistic row for an add that never took is dropped and no row spins
/// forever. The success path is `a_completing_scan_clears_the_scanning_markers`; this is
/// the error mirror through `log_scan_error`.
#[test]
fn a_failed_scan_clears_scanning_markers_and_drops_the_optimistic_row() {
    let _g = config::use_test_config_dir();
    let mut s = settings_state(&[], &[]);
    assert!(s.sources.is_empty(), "no sources before the add");
    // Optimistically add a source: a provisional row appears, marked scanning, and a
    // first progress tick lands before the scan ultimately fails.
    let root = PathBuf::from("D:\\Doomed Add");
    crate::add_local_source_optimistic(&mut s, &root);
    s.scan_progress = Some(ScanProgress {
        phase: soul_player_host::ScanPhase::Discovering,
        done: 0,
        total: 1,
    });
    assert_eq!(
        s.sources.len(),
        1,
        "the provisional row shows while scanning"
    );
    assert!(
        s.scanning_sources.contains(&root),
        "and the added root is marked scanning"
    );

    // The background scan errors out.
    crate::log_scan_error(&mut s, anyhow::anyhow!("scan boom"));

    assert!(
        s.scanning_sources.is_empty(),
        "a failed scan stops every Scanning line so no row spins forever"
    );
    assert!(
        s.scan_progress.is_none(),
        "and retires the title-bar activity widget"
    );
    assert!(
        s.sources.is_empty(),
        "the optimistic row for an add that never took is reconciled away (the host has no such source)"
    );
}

/// The title-bar activity pulse must keep breathing while a local source is mid-scan even
/// before any `ScanProgress` has landed (the window right after an optimistic add, when
/// `scan_progress` is still `None`): the `scanning_sources` gate in `spectrum_poll` keeps
/// the frame clock ticking and advances `scan_anim`. Without it the pulse would freeze
/// until the first progress tick.
#[test]
fn a_scanning_source_keeps_the_activity_pulse_alive() {
    let mut s = State::new(PlayerHandle::offline());
    // Mid-scan, but no progress yet and nothing playing or loading remotely.
    s.scanning_sources = vec![PathBuf::from("D:\\Music")];
    assert!(
        s.scan_progress.is_none(),
        "no determinate progress has landed yet"
    );
    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.poll = Some(spectrum_poll);
    // The poll only touches `scan_anim` inside its `scanning` branch, so a changed value
    // at frame time `2.5` proves the `scanning_sources` gate fired.
    rt.frame(2.5);
    assert!(
        (rt.state.scan_anim - 2.5).abs() < 1e-3,
        "a scanning source advances the activity pulse (scan_anim) even before progress lands, got {}",
        rt.state.scan_anim
    );
}

/// Unix seconds right now, for building a fresh [`RemoteHealth`] probe
/// timestamp directly in a test, with no real server needed (the Inc-2
/// program spec: `SourceStatus`/`RemoteHealth` values are built by hand).
fn test_now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock before the Unix epoch")
        .as_secs()
}

/// An online, fully-populated remote `SourceStatus`, built directly (no
/// server), the Inc-2 Sources panel's job is to render exactly these
/// fields: a Remote badge, an online dot, latency, server version, track
/// count, and a relative last-checked time.
fn online_remote_status(url: &str) -> SourceStatus {
    SourceStatus {
        path: PathBuf::from(url),
        enabled: true,
        available: true,
        track_count: 7,
        kind: SourceKind::Remote {
            url: url.to_string(),
        },
        remote: Some(RemoteHealth {
            online: true,
            latency_ms: Some(42),
            server_version: Some("0.9.0".to_string()),
            index_version: Some(3),
            last_checked_unix: Some(test_now_unix()),
        }),
        index_skew: None,
    }
}

/// An offline remote `SourceStatus`, the [`online_remote_status`] counterpart
/// for the title-bar health indicator's partial/down cases and the health
/// popover's offline row (no latency/version reading, since there was no
/// successful probe to read one from).
fn offline_remote_status(url: &str) -> SourceStatus {
    SourceStatus {
        path: PathBuf::from(url),
        enabled: true,
        available: false,
        track_count: 0,
        kind: SourceKind::Remote {
            url: url.to_string(),
        },
        remote: Some(RemoteHealth {
            online: false,
            latency_ms: None,
            server_version: None,
            index_version: None,
            last_checked_unix: Some(test_now_unix()),
        }),
        index_skew: None,
    }
}

/// A remote whose index is another format version says which side needs an
/// update on its own Sources row; a current remote shows nothing.
#[test]
fn a_stale_remote_row_says_which_side_needs_an_update() {
    let _locale = config::use_test_locale("en");
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::MusicData;
    let mut old = online_remote_status("http://old.test:8080");
    old.index_skew = Some(soul_player_host::IndexSkew::ServerOlder { server: 7, ours: 8 });
    let mut new = online_remote_status("http://new.test:8080");
    new.index_skew = Some(soul_player_host::IndexSkew::ServerNewer { server: 9, ours: 8 });
    let mut odd = online_remote_status("http://odd.test:8080");
    odd.index_skew = Some(soul_player_host::IndexSkew::Unreadable);
    s.sources = vec![old, new, odd, online_remote_status("http://ok.test:8080")];
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    let text = |k: &str| el_info(&rt, k).text;
    assert_eq!(
        text("source-index-skew-0").as_deref(),
        Some("Server needs an update: its library index is format v7, this app reads v8.")
    );
    assert_eq!(
        text("source-index-skew-1").as_deref(),
        Some("This app needs an update: the server library index is format v9, this app reads v8.")
    );
    assert_eq!(
        text("source-index-skew-2").as_deref(),
        Some("The server library index could not be read. Update the server or this app.")
    );
    assert!(
        rt.find("source-index-skew-3").is_none(),
        "a current remote: no notice"
    );
}

/// Inc 2: a Remote source's row renders a Remote badge plus its health
/// telemetry (an online dot + a "42ms" latency reading), while a sibling
/// Local source's row renders a Local badge and NEITHER of those
/// remote-only elements, the "clear local/remote distinction" the
/// program spec asks for. Every new element is keyed.
#[test]
fn remote_source_row_shows_badge_latency_and_online_indicator() {
    let dir = testdata_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(std::slice::from_ref(&dir), &[]);
    s.settings_tab = SettingsTab::MusicData;
    s.sources
        .push(online_remote_status("http://example.test:8080"));
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);

    // Local row (index 0): a Local badge, no remote-only telemetry.
    assert!(
        rt.find("source-badge-0").is_some(),
        "the local row shows a kind badge"
    );
    assert!(
        rt.find("source-latency-0").is_none(),
        "a local row has no latency element"
    );
    assert!(
        rt.find("source-online-0").is_none(),
        "a local row has no online indicator"
    );

    // Remote row (index 1): a Remote badge + its health telemetry.
    assert!(
        rt.find("source-badge-1").is_some(),
        "the remote row shows a kind badge"
    );
    assert!(
        rt.find("source-online-1").is_some(),
        "the remote row shows an online indicator"
    );
    assert_eq!(
        el_info(&rt, "source-latency-1").text.as_deref(),
        Some("42ms"),
        "latency renders as \"42ms\""
    );
}

/// An offline remote reads differently from an online one: the latency
/// reads as the ", " placeholder (never a stale/misleading number) and the
/// online indicator still renders (dim, not green, this test only
/// checks it's present; the color is a rendering detail, not textual).
#[test]
fn offline_remote_source_row_shows_dash_latency_and_offline_dot() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::MusicData;
    s.sources.push(SourceStatus {
        path: PathBuf::from("http://example.test:8080"),
        enabled: true,
        available: false,
        track_count: 0,
        kind: SourceKind::Remote {
            url: "http://example.test:8080".to_string(),
        },
        remote: Some(RemoteHealth {
            online: false,
            latency_ms: None,
            server_version: None,
            index_version: None,
            last_checked_unix: Some(test_now_unix()),
        }),
        index_skew: None,
    });
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);

    assert!(
        rt.find("source-online-0").is_some(),
        "an offline remote still shows its online/offline dot"
    );
    assert_eq!(
        el_info(&rt, "source-latency-0").text.as_deref(),
        Some("—"),
        "no latency reading renders as the dash placeholder"
    );
}

/// Regression: a remote that was JUST connected (its row exists in
/// `s.sources`, the add succeeded, but no health probe has landed yet,
/// `RemoteHealth::last_checked_unix: None`) must NOT render the bare
/// latency/version/last-checked ",,, " trio `offline_remote_source_row_
/// shows_dash_latency_and_offline_dot` pins for a genuinely offline
/// (probed-and-failed) remote. It renders the keyed loading affordance
/// instead, reading "Connecting…", the "better loading than just
/// '- - -'" fix.
#[test]
fn freshly_connected_remote_shows_connecting_not_dash_placeholders() {
    // Holds the locale lock (see `use_test_locale`): this asserts the exact
    // English "Connecting…" string, so it must not interleave with a test
    // that flips the process-global locale (the i18n test race).
    let _locale = config::use_test_locale("en");
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::MusicData;
    s.sources.push(SourceStatus {
        path: PathBuf::from("http://example.test:8080"),
        enabled: true,
        available: false,
        track_count: 3,
        kind: SourceKind::Remote {
            url: "http://example.test:8080".to_string(),
        },
        remote: Some(RemoteHealth {
            online: false,
            latency_ms: None,
            server_version: None,
            index_version: None,
            last_checked_unix: None, // never probed
        }),
        index_skew: None,
    });
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);

    assert!(
        rt.find("source-loading-0").is_some(),
        "a never-probed remote shows the Connecting…/Syncing… loading affordance"
    );
    assert_eq!(
        el_info(&rt, "source-loading-label-0").text.as_deref(),
        Some("Connecting…"),
        "the loading line reads Connecting…, not a bare dash"
    );
    assert!(
        rt.find("source-latency-0").is_none(),
        "no dash-placeholder latency element renders while connecting"
    );
}

/// Regression: a LIVE remote (already probed at least once, with
/// real telemetry) that is mid a manual reconnect/resync
/// (`State::remote_reconnecting`) shows "Syncing…" in place of its
/// (possibly stale) health line, rather than leaving the old
/// latency/version reading up as if nothing were happening.
#[test]
fn live_remote_mid_reconnect_shows_syncing_not_its_health_line() {
    // Holds the locale lock (see `use_test_locale`): asserts the exact
    // English "Syncing…" string, same race guard as the matching note in
    // `freshly_connected_remote_shows_connecting_not_dash_placeholders`.
    let _locale = config::use_test_locale("en");
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let url = "http://example.test:8080";
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::MusicData;
    s.sources.push(online_remote_status(url));
    s.remote_reconnecting = vec![url.to_string()];
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);

    assert!(
        rt.find("source-loading-0").is_some(),
        "a mid-reconnect live remote shows the loading affordance"
    );
    assert_eq!(
        el_info(&rt, "source-loading-label-0").text.as_deref(),
        Some("Syncing…"),
        "mid-reconnect reads Syncing…, distinct from the fresh-connect Connecting… wording"
    );
    assert!(
        rt.find("source-latency-0").is_none(),
        "the stale latency reading is hidden while a resync is in flight"
    );
}

/// Inc 6 item 1: a persisted remote with NO live entry at all in
/// `s.sources` (it failed to reconnect at launch, or hasn't tried yet),
/// the gap this increment closes, where the remote used to simply be
/// absent from the Sources list, still renders: its URL, the offline
/// dot (item (c): the SAME `health_dot` a live-but-unreachable remote
/// uses), no latency element at all (there has been no probe to read one
/// from), and a keyed Reconnect control.
#[test]
fn offline_remote_with_no_live_entry_renders_url_and_reconnect_control() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::MusicData;
    // No `s.sources` entry at all for this url, only the persisted url
    // is known, simulating a remote that never (re)connected this session.
    s.remote_urls = vec!["http://offline-remote.test".to_string()];
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);

    assert!(
        rt.elements()
            .iter()
            .any(|e| e.text.as_deref() == Some("http://offline-remote.test")),
        "the persisted remote's URL renders even with no live entry"
    );
    assert!(
        rt.find("source-online-0").is_some(),
        "the offline row shows the offline dot"
    );
    assert!(
        rt.find("source-latency-0").is_none(),
        "an offline row with no live entry renders no latency element at all"
    );
    assert!(
        rt.find("remote-reconnect-0").is_some(),
        "a keyed Reconnect control renders for the offline remote"
    );
    assert!(
        rt.find("remote-relogin-0").is_some(),
        "a keyed Sign-in-again control renders for the offline remote, so a \
             dead credential is fixable in one click without remove + re-add"
    );
}

/// `merged_source_rows` must never duplicate a source: a persisted
/// `remote_urls` entry that differs from its LIVE `s.sources` entry only
/// by a trailing slash (a real-world mismatch, the host normalizes on
/// add, but a config file written by an older build, or a URL typed
/// with a slash, could still carry one) must collapse onto the SAME row
/// as the live one, not render a second "offline" row alongside it.
#[test]
fn persisted_url_with_trailing_slash_collapses_onto_the_live_row() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::MusicData;
    s.sources
        .push(online_remote_status("http://127.0.0.1:8080"));
    s.remote_urls = vec!["http://127.0.0.1:8080/".to_string()];
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);

    let badge_count = rt
        .elements()
        .iter()
        .filter(|e| {
            e.key
                .as_deref()
                .is_some_and(|k| k.starts_with("source-badge-"))
        })
        .count();
    assert_eq!(
        badge_count, 1,
        "a trailing-slash variant of an already-live url must render ONE row, not two"
    );
    assert!(
        rt.find("source-badge-0").is_some(),
        "the single row is the live one at index 0"
    );
    assert!(
        rt.find("remote-reconnect-0").is_none(),
        "the row is the LIVE (connected) one, so it offers Disconnect, not Reconnect"
    );
}

/// `merged_source_rows` must also dedupe within `s.remote_urls` itself:
/// the same url listed twice (even differing by a trailing slash) must
/// still render only ONE offline row, not one per occurrence.
#[test]
fn duplicate_entries_within_remote_urls_render_only_one_offline_row() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::MusicData;
    s.remote_urls = vec![
        "http://dup-remote.test".to_string(),
        "http://dup-remote.test/".to_string(),
    ];
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);

    let badge_count = rt
        .elements()
        .iter()
        .filter(|e| {
            e.key
                .as_deref()
                .is_some_and(|k| k.starts_with("source-badge-"))
        })
        .count();
    assert_eq!(
        badge_count, 1,
        "two remote_urls entries for the same url (trailing slash aside) must render ONE row"
    );
    assert!(
        rt.find("remote-reconnect-0").is_some(),
        "the single surviving row is still the offline one, with its Reconnect control"
    );
    assert!(
        rt.find("remote-reconnect-1").is_none(),
        "no second offline row for the duplicate entry"
    );
}

/// Regression: pins the host-side rescan fix (soul-player-host commits
/// b2fa8da/103068c + the `rebuild_remote_library` fix alongside this PR) at
/// the UI layer. A rescan's `WatchUpdate.sources` now always carries any
/// still-connected remote alongside the local roots passed to
/// `set_folders`, `apply_watch` must fold that remote in as the SAME live
/// row it already had (telemetry + Disconnect), never demote it to the
/// stale "offline merge" row `merged_source_rows` falls back to for a
/// persisted `remote_urls` entry with no live `s.sources` match. Before the
/// host fix, a rescan's `WatchUpdate` dropped the remote from `.sources`
/// entirely, so this exact fold (a local root's `SourceStatus` plus the
/// SAME remote's `SourceStatus`, both present at once, the shape a fixed
/// rescan now returns) is what must render as one local row + one live
/// remote row, not a duplicate or an offline/Reconnect row.
#[test]
fn apply_watch_keeps_a_rescanned_remote_as_a_live_row_not_offline() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::MusicData;
    // Seed the pre-rescan state the way a real session would: the remote
    // is both connected (s.sources) and persisted (s.remote_urls, as
    // `apply_remote_connect`/`reconnect_remotes_on_startup` leave it).
    s.sources
        .push(online_remote_status("http://127.0.0.1:8080"));
    s.remote_urls = vec!["http://127.0.0.1:8080".to_string()];

    // The WatchUpdate a "Rescan" over a local root now returns (per the
    // host fix): the local root's status AND the retained remote's,
    // still carrying its live health, exactly `set_folders`' shape.
    let up = WatchUpdate {
        views: Vec::new(),
        sources: vec![
            SourceStatus {
                path: PathBuf::from("local-root"),
                enabled: true,
                available: true,
                track_count: 2,
                kind: SourceKind::Local {
                    path: PathBuf::from("local-root"),
                },
                remote: None,
                index_skew: None,
            },
            online_remote_status("http://127.0.0.1:8080"),
        ],
        remap: None,
    };
    apply_watch(&mut s, up);

    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);

    let badge_count = rt
        .elements()
        .iter()
        .filter(|e| {
            e.key
                .as_deref()
                .is_some_and(|k| k.starts_with("source-badge-"))
        })
        .count();
    assert_eq!(
        badge_count, 2,
        "one local row + one remote row after the rescan, no duplicate/offline-merge row"
    );
    assert!(
        rt.find("source-online-1").is_some(),
        "the remote (index 1, after the local root) still renders its live online dot"
    );
    assert_eq!(
        el_info(&rt, "source-latency-1").text.as_deref(),
        Some("42ms"),
        "a rescanned remote keeps its live telemetry, not the offline dash placeholder"
    );
    assert!(
        rt.find("remote-reconnect-1").is_none(),
        "a live remote row shows no Reconnect control"
    );
}

/// Inc 6 item 2: a connected remote's row offers a keyed Disconnect
/// (remove) control, the remote counterpart of a local row's ✕, under
/// its own `remote-remove-{index}` key, wired to `disconnect_remote_source`
/// rather than `remove_folder`.
#[test]
fn connected_remote_row_shows_a_keyed_disconnect_control() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::MusicData;
    s.sources
        .push(online_remote_status("http://example.test:8080"));
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);

    assert!(
        rt.find("remote-remove-0").is_some(),
        "a connected remote row shows a keyed Disconnect control"
    );
}

/// A connected remote row shows the SAME enable/disable checkbox a local
/// root's row has (keyed `enable-{index}`, focusable, labelled),
/// ALONGSIDE the online/offline dot, not instead of it: the toggle is
/// user intent on/off, the dot is live reachability, and a remote row
/// now carries both.
#[test]
fn connected_remote_row_shows_the_enable_toggle_alongside_the_dot() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::MusicData;
    s.sources
        .push(online_remote_status("http://example.test:8080"));
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);

    let toggle = el_info(&rt, "enable-0");
    assert!(
        toggle.focusable,
        "the remote row's enable toggle is focusable"
    );
    assert!(
        toggle.label.as_deref().is_some_and(|l| !l.is_empty()),
        "the remote row's enable toggle carries a non-empty label"
    );
    assert!(
        rt.find("source-online-0").is_some(),
        "the online dot still renders alongside the toggle"
    );
}

/// Regression: a remote source's URL must never be persisted into `config.sources`
/// (the LOCAL watched-folder list). `s.sources` includes remote entries whose
/// `.path` is the server URL; `apply_and_save` must drop those, or the URL is
/// restored next launch as a bogus offline "folder" duplicating the remote (and the
/// duplicate grows by one every save). Asserts the RAW persisted `sources` via
/// `config::load_sources()`, not `load_sources_with_enabled` (which also heals on read).
#[test]
fn apply_and_save_persists_only_local_folders_never_a_remote_url() {
    let _config_guard = config::use_test_config_dir();
    drain_remotes();
    let mut s = State::new(PlayerHandle::offline());
    let local = testdata_dir();
    let up = WatchUpdate {
        views: Vec::new(),
        sources: vec![
            SourceStatus {
                path: local.clone(),
                enabled: true,
                available: true,
                track_count: 3,
                kind: SourceKind::Local {
                    path: local.clone(),
                },
                remote: None,
                index_skew: None,
            },
            online_remote_status("https://sas.soulaudio.co"),
        ],
        remap: None,
    };
    apply_and_save(&mut s, up);
    assert_eq!(
        config::load_sources(),
        vec![local],
        "only the local folder is persisted; the remote URL must not leak into config.sources"
    );
}

/// Regression (symptom: every local track shows the cloud badge after a restart with
/// a remote configured): the startup remote-reconnect apply must read the host's
/// CURRENT library, not a snapshot captured on the reconnect worker, which races the
/// deferred local scan and can hold a remote-first aggregate (every track stamped
/// `remote_source`). `apply_reconnected_remotes` re-reads `host.views()`/`sources()`,
/// so a library scanned after any stale snapshot is reflected rather than clobbered.
#[test]
fn apply_reconnected_remotes_reads_the_live_library_not_a_stale_snapshot() {
    let _config_guard = config::use_test_config_dir();
    let dir = e2e_lib_dir("reconnect-fresh");
    test_fixtures::put(
        &dir,
        "A1.flac",
        &test_fixtures::flac_with_comments(&["ARTIST=Aa", "TITLE=A1"]),
    );
    let host = PlayerHandle::recording();
    host.set_folders(&[dir]).expect("scan the temp library");
    let mut s = State::new(host);
    assert_eq!(s.library.len(), 1, "the fixture scanned into the host");
    // The stale (pre-scan, empty / remote-first) snapshot the OLD worker captured and
    // would have blindly assigned.
    s.library = Vec::new();
    s.sources = Vec::new();

    apply_reconnected_remotes(&mut s);

    assert_eq!(
        s.library.len(),
        1,
        "the apply reads the host's CURRENT views, not the stale snapshot"
    );
    assert_eq!(s.sources.len(), 1, "sources reflect the live local source");
    assert!(
        s.sources.iter().all(|x| x.remote.is_none()),
        "a purely local library has no remote-stamped source"
    );
}

/// Clicking a connected remote row's enable toggle drives
/// `toggle_remote_enabled` with that row's own url: it persists the
/// disabled flag via `config::set_remote_enabled`, the same way clicking
/// a local row's toggle persists through `apply_and_save`. The host-side
/// half (the remote's tracks leaving `views()`) is covered against a
/// REAL connected remote by the host's own
/// `remote_disable_drops_its_tracks_and_reenable_restores_them` (crates/
/// soul-player-host/tests/remote_e2e.rs), this proves the UI wires the
/// press to the right url/flag, not a re-test of the host logic.
#[test]
fn toggling_a_remote_row_persists_the_disabled_flag_for_its_url() {
    let _config_guard = config::use_test_config_dir();
    for url in config::load_remotes() {
        config::remove_remote(&url);
    }
    let url = "http://example.test:8080";
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::MusicData;
    s.sources.push(online_remote_status(url));
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(
        config::load_remotes_disabled().is_empty(),
        "nothing disabled before the click"
    );

    click_key(&mut rt, "enable-0");

    assert_eq!(
        config::load_remotes_disabled(),
        vec![url.to_string()],
        "clicking the toggle persists this remote's url as disabled"
    );
}

/// Inc 6 item 3: while a manual reconnect is in flight for an offline
/// remote (`State::remote_reconnecting`), its row still renders a status
/// line, and the Reconnect control switches to its disabled/inert shape
/// (not focusable) so a double press, or the periodic poller probing
/// mid-attempt, can't start a second reconnect for the same url.
#[test]
fn offline_remote_row_shows_an_inert_reconnect_control_while_in_flight() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::MusicData;
    s.remote_urls = vec!["http://offline-remote.test".to_string()];
    s.remote_reconnecting = vec!["http://offline-remote.test".to_string()];
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);

    assert!(
        rt.find("remote-status-0").is_some(),
        "the offline row still renders a status line while reconnecting"
    );
    assert!(
        !el_info(&rt, "remote-reconnect-0").focusable,
        "the Reconnect control is inert while already reconnecting"
    );
}

/// Inc 6 item 2 (behavior): disconnecting drops the url from the
/// in-memory bookkeeping (`remote_urls`) AND the persisted config
/// (`config::remove_remote`), so a disconnected remote neither lingers
/// as a phantom offline row nor comes back on the next launch.
#[test]
fn disconnect_remote_source_drops_url_from_state_and_config() {
    let _config_guard = config::use_test_config_dir();
    drain_remotes();
    let url = "http://disconnect-me.test";
    config::save_remote(url);
    let mut s = State::new(PlayerHandle::offline());
    s.remote_urls = vec![url.to_string()];

    disconnect_remote_source(&mut s, url.to_string());

    assert!(
        s.remote_urls.is_empty(),
        "the url drops out of the in-memory bookkeeping"
    );
    assert!(
        config::load_remotes().is_empty(),
        "the url drops out of the persisted config"
    );
}

/// Inc 6 item 3 (behavior): a reconnect already in flight for a url
/// guards against a second concurrent attempt for the SAME url,
/// pressing Reconnect twice (or the periodic poller firing mid-attempt)
/// can't start two reconnects racing each other.
#[test]
fn reconnect_remote_now_guards_against_a_second_concurrent_attempt() {
    let mut s = State::new(PlayerHandle::offline());
    let url = "http://already-reconnecting.test".to_string();
    s.remote_reconnecting = vec![url.clone()];

    reconnect_remote_now(&mut s, url.clone());

    assert_eq!(
        s.remote_reconnecting,
        vec![url],
        "a second attempt for the same url already in flight is a no-op"
    );
}

/// `relogin_remote` shares `reconnect_remote_now`'s in-flight guard: a
/// relogin (or reconnect) already running for a url makes a second press a
/// no-op, so a stray double-click can't open two browser logins racing for
/// the same source. (Only the guard's early return is exercised here, the
/// success path would open the system browser, untestable headlessly.)
#[test]
fn relogin_remote_guards_against_a_second_concurrent_attempt() {
    let mut s = State::new(PlayerHandle::offline());
    let url = "http://already-relogging-in.test".to_string();
    s.remote_reconnecting = vec![url.clone()];

    relogin_remote(&mut s, url.clone());

    assert_eq!(
        s.remote_reconnecting,
        vec![url],
        "a relogin for a url already in flight is a no-op (no second browser login)"
    );
}

/// Inc 6 item 3 (behavior): a failed manual reconnect (no stored
/// credential, the common case in a fresh test config dir) still
/// clears the transient "reconnecting" state, the row must not get
/// stuck reading "reconnecting…" forever just because the attempt
/// didn't succeed, mirroring the startup reconnect's "never surfaced as
/// an error, never stuck" policy.
#[test]
fn reconnect_remote_now_clears_the_transient_state_on_failure() {
    let mut s = State::new(PlayerHandle::offline());
    let url = "http://unreachable-remote.invalid".to_string();

    reconnect_remote_now(&mut s, url);

    assert!(
        s.remote_reconnecting.is_empty(),
        "the transient reconnecting state clears whichever way the attempt ends"
    );
}

/// Robustness: a failed manual reconnect must leave the url LISTED in
/// `remote_urls`, the persisted-remote bookkeeping `merged_source_rows`
/// renders an offline row from (see `offline_remote_with_no_live_entry_
/// renders_url_and_reconnect_control`). `reconnect_remote_now` never
/// touches `remote_urls` on any path, but a future refactor easily could
/// (e.g. folding it into the same cleanup as `remote_reconnecting`), this
/// pins the "never drop a configured remote on a transient failure" rule
/// the module doc already states.
#[test]
fn reconnect_remote_now_failure_keeps_the_url_in_remote_urls() {
    let mut s = State::new(PlayerHandle::offline());
    let url = "http://unreachable-remote.invalid".to_string();
    s.remote_urls = vec![url.clone()];

    reconnect_remote_now(&mut s, url.clone());

    assert_eq!(
        s.remote_urls,
        vec![url],
        "a failed reconnect must not drop the url from the persisted-remote list"
    );
}

/// Robustness: `remote_health_refreshing` guards `refresh_remote_health`
/// against a second overlapping probe (the periodic poller and an
/// on-demand refresh racing each other), documented on the function but,
/// until now, never actually exercised. With the flag already set, a call
/// must be a complete no-op: it returns before touching the host OR
/// `s.sources`, so a stale-but-in-flight refresh can never stomp a fresher
/// one that's about to land.
#[test]
fn refresh_remote_health_guards_against_a_second_concurrent_probe() {
    let mut s = State::new(PlayerHandle::offline());
    let marker = vec![online_remote_status("http://marker.test")];
    s.sources = marker.clone();
    s.remote_health_refreshing = true;

    refresh_remote_health(&mut s);

    assert_eq!(
        s.sources, marker,
        "a refresh already in flight must not overwrite sources()"
    );
    assert!(
        s.remote_health_refreshing,
        "the guard flag is untouched by the no-op call"
    );
}

/// Robustness: re-enabling a remote through `toggle_remote_enabled`
/// clears its persisted disabled flag, the restore half of "toggling a
/// remote off then on restores it". The disable direction is already
/// covered end-to-end via a UI click
/// (`toggling_a_remote_row_persists_the_disabled_flag_for_its_url`); that
/// test can't also exercise re-enabling in the same `Runtime` session
/// because disabling repopulates `s.sources` from the (unconfigured,
/// offline) host, which drops the row the click target lived on. Calling
/// the function directly sidesteps that and proves the other direction of
/// the SAME persistence seam `config::set_remote_enabled` round-trips.
#[test]
fn toggle_remote_enabled_true_clears_a_previously_disabled_urls_persisted_flag() {
    let _config_guard = config::use_test_config_dir();
    let url = "http://re-enable-me.test";
    config::set_remote_enabled(url, false);
    assert_eq!(
        config::load_remotes_disabled(),
        vec![url.to_string()],
        "sanity: the url starts disabled"
    );
    let mut s = State::new(PlayerHandle::offline());

    toggle_remote_enabled(&mut s, url.to_string(), true);

    assert!(
        config::load_remotes_disabled().is_empty(),
        "re-enabling clears the url's persisted disabled flag"
    );
}

/// Inc 6 item 4: a connected remote's live `index_version` reading above
/// the version recorded at its last actual sync (`remote_synced_index`)
/// shows the "update available" cue with a keyed Sync-now action (reusing
/// the same reconnect/re-sync control).
#[test]
fn update_available_cue_shows_when_live_version_exceeds_the_synced_one() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::MusicData;
    let url = "http://example.test:8080";
    let mut status = online_remote_status(url);
    if let Some(health) = &mut status.remote {
        health.index_version = Some(4);
    }
    s.sources.push(status);
    s.remote_synced_index.insert(url.to_string(), 3);
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);

    assert!(
        rt.find("remote-update-0").is_some(),
        "a newer live index version than the last synced one shows the update cue"
    );
    assert!(
        rt.find("remote-reconnect-0").is_some(),
        "the cue offers a keyed Sync-now action"
    );
}

/// Inc 6 item 4 (negative case): a remote already caught up to its last
/// synced index version shows no update cue, `online_remote_status`
/// reports `index_version: Some(3)`, matching what we record as synced.
#[test]
fn update_available_cue_is_absent_when_already_caught_up() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::MusicData;
    let url = "http://example.test:8080";
    s.sources.push(online_remote_status(url));
    s.remote_synced_index.insert(url.to_string(), 3);
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);

    assert!(
        rt.find("remote-update-0").is_none(),
        "no cue when the live version matches the last synced one"
    );
}

/// The periodic poller auto-pulls exactly the connected remotes whose live
/// catalog version has advanced past the last synced baseline, the same
/// predicate as the "update available" cue, but driving an automatic
/// re-sync rather than a manual button. (Selection only; the reconnect glue
/// is the already-tested `reconnect_remote_now`.)
#[test]
fn remotes_needing_sync_picks_only_the_advanced_connected_ones() {
    let mut s = settings_state(&[], &[]);
    let fresh = "http://fresh.test:8080"; // live 5 > synced 3 -> needs sync
    let caught_up = "http://same.test:8080"; // live 3 == synced 3 -> no
    let unseen = "http://new.test:8080"; // live 3, no baseline yet -> no

    let mut fresh_status = online_remote_status(fresh);
    if let Some(h) = &mut fresh_status.remote {
        h.index_version = Some(5);
    }
    s.sources.push(fresh_status);
    s.remote_synced_index.insert(fresh.to_string(), 3);

    s.sources.push(online_remote_status(caught_up)); // index_version Some(3)
    s.remote_synced_index.insert(caught_up.to_string(), 3);

    s.sources.push(online_remote_status(unseen)); // Some(3), no baseline

    assert_eq!(remotes_needing_sync(&s), vec![fresh.to_string()]);
}

/// A disabled remote is never auto-pulled even when its server advanced,
/// its tracks are intentionally out of the aggregate, so re-fetching them
/// would be pointless churn.
#[test]
fn remotes_needing_sync_skips_disabled_remotes() {
    let mut s = settings_state(&[], &[]);
    let url = "http://off.test:8080";
    let mut status = online_remote_status(url);
    status.enabled = false;
    if let Some(h) = &mut status.remote {
        h.index_version = Some(9);
    }
    s.sources.push(status);
    s.remote_synced_index.insert(url.to_string(), 1);
    assert!(remotes_needing_sync(&s).is_empty());
}

/// An offline remote (no live index reading) is not auto-pulled, there is
/// nothing to compare against, and reconnecting it is the offline row's job,
/// not the version-advanced auto-sync's.
#[test]
fn remotes_needing_sync_skips_offline_remotes() {
    let mut s = settings_state(&[], &[]);
    let url = "http://down.test:8080";
    s.sources.push(offline_remote_status(url)); // index_version None
    s.remote_synced_index.insert(url.to_string(), 1);
    assert!(remotes_needing_sync(&s).is_empty());
}

/// The Rescan action force-resyncs every ENABLED remote regardless of a
/// detected version change (a plain local-root reconcile rebuilds remote
/// tracks from cached blobs and would miss server-side additions); a
/// disabled remote and local roots are excluded.
#[test]
fn enabled_remote_urls_lists_enabled_remotes_only() {
    let mut s = settings_state(&[], &[]);
    let on = "http://on.test:8080";
    let off = "http://off.test:8080";
    s.sources.push(online_remote_status(on));
    let mut disabled = online_remote_status(off);
    disabled.enabled = false;
    s.sources.push(disabled);
    s.sources.push(SourceStatus {
        path: PathBuf::from("/music"),
        enabled: true,
        available: true,
        track_count: 3,
        kind: SourceKind::Local {
            path: PathBuf::from("/music"),
        },
        remote: None,
        index_skew: None,
    });
    assert_eq!(enabled_remote_urls(&s), vec![on.to_string()]);
}

/// Several remotes advancing at once are all returned, in `sources` order,
/// the poller pulls each rather than only the first it finds.
#[test]
fn remotes_needing_sync_returns_all_advanced_in_source_order() {
    let mut s = settings_state(&[], &[]);
    for (url, live) in [("http://a.test:8080", 4u64), ("http://b.test:8080", 7)] {
        let mut st = online_remote_status(url);
        if let Some(h) = &mut st.remote {
            h.index_version = Some(live);
        }
        s.sources.push(st);
        s.remote_synced_index.insert(url.to_string(), 1);
    }
    assert_eq!(
        remotes_needing_sync(&s),
        vec![
            "http://a.test:8080".to_string(),
            "http://b.test:8080".to_string()
        ],
    );
}

/// Only a STRICTLY greater live version counts: a live reading at or below
/// the synced baseline (a server reindex that lowered the counter, or a
/// stale probe) must not trigger a pointless re-sync. Guards `>` vs `>=`/`!=`.
#[test]
fn remotes_needing_sync_ignores_a_live_version_at_or_below_baseline() {
    let mut s = settings_state(&[], &[]);
    let url = "http://roll.test:8080";
    let mut st = online_remote_status(url);
    if let Some(h) = &mut st.remote {
        h.index_version = Some(2); // below the synced baseline
    }
    s.sources.push(st);
    s.remote_synced_index.insert(url.to_string(), 5);
    assert!(remotes_needing_sync(&s).is_empty());
}

/// The auto-sync converges: once a pull records the fresh version as synced
/// (`record_synced_index`), the same remote no longer needs syncing, the
/// loop-prevention guarantee that keeps the 30s poller from re-pulling an
/// already-current remote forever.
#[test]
fn remotes_needing_sync_is_empty_after_recording_the_synced_index() {
    let mut s = settings_state(&[], &[]);
    let url = "http://conv.test:8080";
    let mut st = online_remote_status(url);
    if let Some(h) = &mut st.remote {
        h.index_version = Some(8);
    }
    s.sources.push(st);
    s.remote_synced_index.insert(url.to_string(), 3);
    assert_eq!(remotes_needing_sync(&s), vec![url.to_string()]);

    // Simulate the successful pull catching the baseline up to the live
    // version (what `reconnect_remote_now` does via `record_synced_index`).
    let sources = s.sources.clone();
    record_synced_index(&mut s, url, &sources);
    assert!(
        remotes_needing_sync(&s).is_empty(),
        "after the pull records the fresh version, the remote is caught up",
    );
}

/// No remotes at all (only local roots) → nothing to force-resync on Rescan.
#[test]
fn enabled_remote_urls_is_empty_with_only_local_sources() {
    let mut s = settings_state(&[], &[]);
    s.sources.push(SourceStatus {
        path: PathBuf::from("/music"),
        enabled: true,
        available: true,
        track_count: 3,
        kind: SourceKind::Local {
            path: PathBuf::from("/music"),
        },
        remote: None,
        index_skew: None,
    });
    assert!(enabled_remote_urls(&s).is_empty());
}

/// The leading enable toggle is a focusable control that disables its source:
/// clicking it flips `enabled` off and the (now-disabled) source stops
/// contributing tracks, emptying the aggregated library.
#[test]
fn toggling_a_source_disables_it() {
    // The toggle persists via apply_and_save, isolate config to a temp dir.
    let _config_guard = config::use_test_config_dir();
    let dir = testdata_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(std::slice::from_ref(&dir), &[]);
    s.settings_tab = SettingsTab::MusicData;
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    // Precondition: an enabled, available source contributes its tracks.
    assert!(rt.state.sources[0].enabled, "source starts enabled");
    assert!(
        !rt.state.library.is_empty(),
        "an enabled source contributes tracks"
    );
    let toggle = "enable-0".to_string();
    assert!(
        el_info(&rt, &toggle).focusable,
        "the enable toggle is keyboard-focusable"
    );
    click_key(&mut rt, &toggle);
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        !rt.state.sources[0].enabled,
        "clicking the toggle disables the source"
    );
    assert!(
        rt.state.library.is_empty(),
        "a disabled source contributes no tracks"
    );
}

#[test]
fn sidebar_has_library_and_settings_nav() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(
        State::new(PlayerHandle::offline()),
        view,
        (1100.0, 720.0),
        env,
    );
    rt.frame(0.0);
    assert!(rt.find("nav-library").is_some());
    assert!(rt.find("nav-settings").is_some());
}

#[test]
fn settings_shows_appearance_theme_options() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(settings_state(&[], &[]), view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(
        rt.find("appearance").is_some(),
        "Settings has an Appearance section"
    );
    assert!(rt.find("theme-card-system").is_some());
    assert!(rt.find("theme-card-day").is_some());
    assert!(rt.find("theme-card-night").is_some());
    assert!(rt.find("album-year-original").is_some());
    assert!(rt.find("album-year-release").is_some());
}

#[test]
fn settings_shows_replaygain_section_with_on_off_toggle() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::Audio;
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(
        rt.find("sp-stage-replaygain").is_some(),
        "Settings → Audio has a ReplayGain stage card"
    );
    assert!(
        rt.find("rg-toggle").is_some(),
        "ReplayGain is a single On/Off toggle"
    );
    // The old Track/Album mode buttons and preamp slider are gone (on/off only).
    for gone in ["rg-track", "rg-album", "rg-preamp"] {
        assert!(rt.find(gone).is_none(), "{gone} removed (on/off only)");
    }
}

/// Settings toggle buttons match the old app's control metrics: ~36 pt tall
/// (py 8 + a 14 pt label), the same button height the original's settings
/// controls use. Measured on the album-year toggle (the theme picker is now
/// a grid of taller preview cards, not a toggle row).
#[test]
fn settings_toggle_buttons_are_36pt_tall() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(settings_state(&[], &[]), view, (1100.0, 720.0), env);
    rt.frame(0.0);
    let ([_, _, _, h], _) = rt
        .presented("album-year-original")
        .expect("the Appearance section renders a toggle button");
    assert!(
        (h - 36.0).abs() <= 4.0,
        "a settings toggle is ~36 pt tall (old app's control height), got {h}"
    );
}

/// The slider thumb is hidden at rest and fades in on hover, the old app's
/// ProgressBar `opacity: isHovering ? 1 : 0`, driven here by `group_opacity`.
/// Rendered as a lone slider so the `knob` key is unambiguous.
#[test]
fn slider_thumb_is_hidden_until_hover() {
    fn solo_slider(_s: &State, cx: &mut Cx<State>) -> El {
        let p = theme::day();
        col().padding(40.0).child(crate::views::slider::slider(
            "solo",
            0.5,
            false,
            cx,
            &p,
            |_s: &mut State, _v: f32| {},
            |_s: &mut State, _v: f32| {},
        ))
    }
    let env = Env {
        system_dark: false,
        scale: 2.0,
    };
    let mut rt = Runtime::new(
        State::new(PlayerHandle::offline()),
        solo_slider,
        (400.0, 200.0),
        env,
    );
    for _ in 0..10 {
        rt.frame(0.05);
    }
    let (_, rest) = rt.presented("solo-knob").expect("the slider thumb renders");
    assert!(rest < 0.2, "thumb is hidden at rest (opacity {rest})");

    let (cx_pt, cy_pt) = rt.find("solo").expect("the slider is present");
    rt.pointer_move(cx_pt, cy_pt);
    for _ in 0..16 {
        rt.frame(0.05);
    }
    let (_, hov) = rt.presented("solo-knob").expect("the slider thumb renders");
    assert!(hov > 0.8, "thumb fades in on hover (opacity {hov})");
}

/// Transport controls are disabled, dimmed to 0.5 and inert, when there is
/// no current track, as the old app's `disabled={!hasCurrentTrack}` →
/// `opacity-0.5`; full opacity once a track is loaded.
#[test]
fn transport_is_disabled_with_no_current_track() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    // Nothing loaded → the play/pause button is dimmed.
    let mut idle = State::new(PlayerHandle::offline());
    idle.sidebar_collapsed = false; // the transport lives in the sidebar
    let mut rt = Runtime::new(idle, view, (1100.0, 720.0), env);
    for _ in 0..6 {
        rt.frame(0.05);
    }
    let (_, off) = rt.presented("play-pause").expect("transport renders");
    assert!(
        (off - 0.5).abs() < 0.12,
        "disabled transport is dimmed to ~0.5 (opacity {off})"
    );

    // A loaded track → full opacity.
    let mut live = State::new(PlayerHandle::offline());
    live.sidebar_collapsed = false;
    live.now_playing_id = Some(42);
    let mut rt = Runtime::new(live, view, (1100.0, 720.0), env);
    for _ in 0..6 {
        rt.frame(0.05);
    }
    let (_, on) = rt.presented("play-pause").expect("transport renders");
    assert!(on > 0.9, "enabled transport is full opacity (opacity {on})");
}

/// `has_next_track` drives whether the Next control is live: it is true when a manual
/// track is queued, when there is a later track in the context, or under repeat-all
/// (which wraps), and false at the natural end of a non-repeating queue, where core's
/// `next` is a no-op and the button should grey out rather than do nothing.
#[test]
fn has_next_track_reflects_queue_context_and_repeat() {
    let mut s = State::new(PlayerHandle::offline());
    assert!(!s.has_next_track(), "an empty queue has no next track");

    // Partway through a 3-track context: Next can advance.
    s.context_len = 3;
    s.context_pos = 0;
    assert!(s.has_next_track(), "mid-context, Next advances");

    // Last context track, repeat off, nothing queued: no next -> Next greys out.
    s.context_pos = 2;
    assert!(
        !s.has_next_track(),
        "at the last track with repeat off and an empty manual queue, Next is dead"
    );

    // A manually queued track revives Next.
    s.up_next = vec![9];
    assert!(
        s.has_next_track(),
        "a queued track gives Next somewhere to go"
    );
    s.up_next.clear();

    // So does repeat-all (it wraps to the top).
    s.repeat = RepeatMode::All;
    assert!(
        s.has_next_track(),
        "repeat-all wraps, so Next is always live"
    );
}

/// The play button of an album that is already playing toggles pause/resume
/// (the old app's MediaCard), instead of restarting it from the top,
/// end-to-end through the real button press, not just the decision fn.
#[test]
fn the_play_button_of_the_active_album_toggles_instead_of_restarting() {
    let mut s = State::new(PlayerHandle::recording());
    s.sidebar_collapsed = false;
    s.library = vec![album_track(1, "T1"), album_track(2, "T2")]; // album "Alb", ids 1,2
    s.route = Route::Albums;
    s.now_playing_id = Some(1); // a track of this album is the current one
    s.playing = true;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    click(&mut rt, "play-btn");
    assert_eq!(
        rt.state.host.recorded_commands(),
        vec![Command::TogglePlay],
        "an already-playing album toggles rather than restarting"
    );
}

/// A track built with an explicit source (`None` = local, `Some(host)` = a remote host) and a
/// shared artist/genre so every track scores for radio: used to prove source scoping.
fn sourced_track(id: u32, remote: Option<&str>) -> soul_player_host::TrackView {
    soul_player_host::TrackView {
        id,
        title: Some(format!("T{id}")),
        artist: Some("A".into()),
        album: Some("Alb".into()),
        genre: Some("Rock".into()),
        duration_secs: 1.0,
        remote_source: remote.map(|h| h.to_string()),
        album_key: crate::views::albums::test_album_key(Some("Alb")),
        ..Default::default()
    }
}

/// On-demand radio: `start_radio_from` seeds a radio session from an explicit track set, plays
/// the generated batch via `PlayRadio` (which parks the current context in the backend), and
/// arms the swap guard.
#[test]
fn start_radio_from_seeds_an_on_demand_radio_session() {
    let mut s = State::new(PlayerHandle::recording());
    s.library = vec![
        sourced_track(1, None),
        sourced_track(2, None),
        sourced_track(3, None),
    ];
    s.start_radio_from(vec![1]);

    assert!(s.radio_session, "a radio session is live");
    assert!(
        s.radio_context.is_some(),
        "the generated radio set is recorded"
    );
    assert!(
        s.radio_suppress_start.is_some(),
        "the end-of-queue heuristic is held off until the first radio track is live"
    );
    let cmds = s.host.recorded_commands();
    assert!(
        cmds.iter().any(|c| matches!(c, Command::PlayRadio { .. })),
        "the generated radio batch is played via PlayRadio, got {cmds:?}"
    );
}

/// Radio stays on the seed's SOURCE: a local-seeded radio never surfaces remote tracks, and a
/// remote-seeded one stays on that host (addresses radio pulling from the whole library).
#[test]
fn radio_scopes_candidates_to_the_seed_source() {
    let mut s = State::new(PlayerHandle::offline());
    s.library = vec![
        sourced_track(1, None),
        sourced_track(2, None),
        sourced_track(3, Some("host")),
        sourced_track(4, Some("host")),
    ];

    // Seeded from a LOCAL track -> only local candidates (id 1 is the seed, excluded).
    let (ids, _) = s.radio_batch_from_seed(&[1]);
    assert!(!ids.is_empty(), "a similar local track exists to pick");
    assert!(
        ids.iter()
            .all(|id| s.track(*id).is_some_and(|t| t.remote_source.is_none())),
        "a local-seeded radio stays local, got {ids:?}"
    );

    // Seeded from a REMOTE track -> only that host's candidates.
    let (ids, _) = s.radio_batch_from_seed(&[3]);
    assert!(!ids.is_empty(), "a similar remote track exists to pick");
    assert!(
        ids.iter().all(|id| s
            .track(*id)
            .is_some_and(|t| t.remote_source.as_deref() == Some("host"))),
        "a remote-seeded radio stays on the same host, got {ids:?}"
    );
}

/// Clicking a SPECIFIC track seats the exact track even under shuffle. Core treats `start` as a
/// play-order position, so with shuffle on a plain context start would land on the wrong track;
/// `play_track_in_context` plays it in order, then re-enables shuffle anchored to it. Shuffle off
/// is a plain reset + play at the clicked index.
#[test]
fn play_track_in_context_seats_the_clicked_track_under_shuffle() {
    let mut off = State::new(PlayerHandle::recording());
    off.shuffle = false;
    off.play_track_in_context(vec![1, 2, 3], 2);
    assert_eq!(
        off.host.recorded_commands(),
        vec![
            Command::ClearQueue,
            Command::PlayContext {
                ids: vec![1, 2, 3],
                start: 2,
            },
        ],
        "shuffle off: just reset the queue and play at the clicked index"
    );

    let mut on = State::new(PlayerHandle::recording());
    on.shuffle = true;
    on.play_track_in_context(vec![1, 2, 3], 2);
    assert_eq!(
        on.host.recorded_commands(),
        vec![
            Command::SetShuffle(false),
            Command::ClearQueue,
            Command::PlayContext {
                ids: vec![1, 2, 3],
                start: 2,
            },
            Command::SetShuffle(true),
        ],
        "shuffle on: play the exact clicked track, then re-enable shuffle anchored to it"
    );
}

/// Next pressed at the end of the queue with radio-autoplay on starts a radio CONTINUATION
/// (seeded from the current context) instead of doing nothing. `has_next_track` is false here, so
/// the Next button routes to `start_radio_continuation`.
#[test]
fn next_at_end_with_radio_on_starts_a_continuation() {
    let mut s = State::new(PlayerHandle::recording());
    s.radio_autoplay = true;
    s.library = vec![
        sourced_track(1, None),
        sourced_track(2, None),
        sourced_track(3, None),
    ];
    // At the last track of a 1-track-remaining context: no real next.
    s.now_playing_id = Some(1);
    s.context_len = 1;
    s.context_pos = 0;
    assert!(!s.has_next_track(), "no real next at the end");

    s.start_radio_continuation();
    assert!(s.radio_session, "Next-at-end starts a radio session");
    assert!(
        s.host
            .recorded_commands()
            .iter()
            .any(|c| matches!(c, Command::PlayRadio { .. })),
        "a radio batch is played"
    );
}

/// Playing an album while a radio session is active fully ENDS the radio and never re-adds it:
/// the explicit play resets the session + clears the radio-filled manual band, and the top-up is
/// guarded off once the session ends. Guards the "playing an album added radio instead of the
/// album" report.
#[test]
fn playing_a_context_ends_an_active_radio_and_never_re_adds_it() {
    let mut s = State::new(PlayerHandle::recording());
    s.radio_autoplay = true;
    // An active radio session: radio is the context, with a topped-up radio track queued.
    s.radio_session = true;
    s.radio_context = Some([101u32, 102, 103, 104].into_iter().collect());
    s.now_playing_id = Some(101);
    s.context_ids = vec![102, 103];
    s.up_next = vec![104];
    s.playing = true;

    s.play_context(vec![1, 2, 3], 0);
    assert!(
        !s.radio_session,
        "the radio session ends on an explicit play"
    );
    assert!(s.radio_context.is_none(), "the radio set is cleared");
    let cmds = s.host.recorded_commands();
    assert!(
        cmds.contains(&Command::ClearQueue),
        "the radio-filled manual band is cleared, got {cmds:?}"
    );
    assert!(
        cmds.iter()
            .any(|c| matches!(c, Command::PlayContext { ids, start: 0 } if ids == &vec![1, 2, 3])),
        "the album plays as the new context, got {cmds:?}"
    );

    // With the album now live, the top-up must NOT re-append radio tracks.
    s.up_next = vec![];
    s.context_ids = vec![2, 3];
    s.now_playing_id = Some(1);
    let before = s.host.recorded_commands().len();
    s.maybe_top_up_radio();
    assert_eq!(
        s.host.recorded_commands().len(),
        before,
        "no radio is topped up onto the freshly-played album"
    );
}

fn album_track(id: u32, title: &str) -> soul_player_host::TrackView {
    soul_player_host::TrackView {
        id,
        title: Some(title.to_string()),
        artist: Some("A".into()),
        album: Some("Alb".into()),
        genre: Some("Rock".into()),
        duration_secs: 1.0,
        remote_source: None,
        original_date: 0,
        release_date: 0,
        loudness: None,
        format: None,
        album_key: crate::views::albums::test_album_key(Some("Alb")),
        ..Default::default()
    }
}

fn artist_track(id: u32, artist: &str) -> soul_player_host::TrackView {
    soul_player_host::TrackView {
        id,
        title: Some(format!("T{id}")),
        artist: Some(artist.into()),
        album: Some("Alb".into()),
        genre: Some("Rock".into()),
        duration_secs: 1.0,
        remote_source: None,
        original_date: 0,
        release_date: 0,
        loudness: None,
        format: None,
        album_key: crate::views::albums::test_album_key(Some("Alb")),
        ..Default::default()
    }
}

fn genre_track(id: u32, genre: &str) -> soul_player_host::TrackView {
    soul_player_host::TrackView {
        id,
        title: Some(format!("T{id}")),
        artist: Some("A".into()),
        album: Some("Alb".into()),
        genre: Some(genre.into()),
        duration_secs: 1.0,
        remote_source: None,
        original_date: 0,
        release_date: 0,
        loudness: None,
        format: None,
        album_key: crate::views::albums::test_album_key(Some("Alb")),
        ..Default::default()
    }
}

/// The sidebar offers an Artists nav entry alongside Tracks and Albums.
#[test]
fn the_sidebar_offers_an_artists_nav_item() {
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    assert!(
        rt.find("nav-artists").is_some(),
        "the Artists nav item renders"
    );
}

/// Clicking an artist card opens that artist's detail page (and issues no
/// playback), the library grouped by artist, first-seen order.
#[test]
fn clicking_an_artist_card_opens_the_detail_page() {
    let mut s = State::new(PlayerHandle::recording());
    s.sidebar_collapsed = false;
    s.library = vec![artist_track(1, "Bach"), artist_track(2, "Satie")];
    s.route = Route::Artists;
    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    click(&mut rt, "card-text"); // the first grouped artist's title (Bach)
    assert!(
        matches!(rt.state.route, Route::Artist),
        "the card opens the artist detail page"
    );
    assert_eq!(rt.state.open_artist.as_deref(), Some("Bach"));
    assert!(
        rt.state.host.recorded_commands().is_empty(),
        "opening an artist does not start playback"
    );
}

/// The artist detail page lists the artist's tracks, with a Play All that
/// plays them from the top and a back link.
#[test]
fn the_artist_detail_lists_tracks_with_play_all_and_back() {
    let mut s = State::new(PlayerHandle::recording());
    s.sidebar_collapsed = false;
    s.library = vec![
        artist_track(1, "Bach"),
        artist_track(2, "Bach"),
        artist_track(3, "Satie"),
    ];
    s.route = Route::Artist;
    s.open_artist = Some("Bach".into());
    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    assert!(
        rt.find("artist-header").is_some(),
        "the detail header renders"
    );
    assert!(rt.find("detail-back").is_some(), "a back link renders");
    assert!(
        rt.find("track-1").is_some(),
        "the artist's tracks are listed (shared track row, keyed by id)"
    );
    assert!(
        rt.find("track-cover-1").is_none(),
        "artist Top-Songs rows show no cover thumbnail (the artist avatar is the hero)"
    );
    click(&mut rt, "artist-play-all");
    assert_eq!(
        rt.state.host.recorded_commands(),
        vec![
            Command::ClearQueue,
            Command::PlayContext {
                ids: vec![1, 2],
                start: 0
            }
        ],
        "Play All plays only this artist's tracks, from the top"
    );
}

/// The artist detail's Top-Songs rows share the one `views::track_row`
/// with the main track list and the album detail page, so a remote
/// track there shows the same cloud badge + hover tooltip too.
#[test]
fn the_artist_detail_page_shows_the_remote_badge_for_a_remote_track() {
    let _locale = config::use_test_locale("en");
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    s.library = vec![
        soul_player_host::TrackView {
            id: 1,
            title: Some("Streamed".into()),
            artist: Some("Bach".into()),
            album: Some("Alb".into()),
            genre: Some("Rock".into()),
            duration_secs: 1.0,
            remote_source: Some("listen.home.lan".into()),
            original_date: 0,
            release_date: 0,
            loudness: None,
            format: None,
            album_key: crate::views::albums::test_album_key(Some("Alb")),
            ..Default::default()
        },
        soul_player_host::TrackView {
            id: 2,
            title: Some("OnDisk".into()),
            artist: Some("Bach".into()),
            album: Some("Alb".into()),
            genre: Some("Rock".into()),
            duration_secs: 1.0,
            remote_source: None,
            original_date: 0,
            release_date: 0,
            loudness: None,
            format: None,
            album_key: crate::views::albums::test_album_key(Some("Alb")),
            ..Default::default()
        },
    ];
    s.route = Route::Artist;
    s.open_artist = Some("Bach".into());
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    let badge_visible = |rt: &Runtime<State>, key: &str| {
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some(key) && e.opacity > 0.01)
    };
    assert!(
        badge_visible(&rt, "track-remote-1"),
        "a remote track's artist-detail row should show the remote badge"
    );
    assert!(
        !badge_visible(&rt, "track-remote-2"),
        "a local track's artist-detail row should not show a remote badge"
    );
    let help = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("track-remote-1"))
        .and_then(|e| e.help);
    assert_eq!(
        help.as_deref(),
        Some("Streams from listen.home.lan"),
        "the artist-detail remote badge's tooltip should name the source host"
    );
}

/// The artist detail shows both a Top-Songs section and a Discography grid.
#[test]
fn the_artist_detail_has_top_songs_and_discography() {
    let mut s = State::new(PlayerHandle::recording());
    s.sidebar_collapsed = false;
    // Two albums for Bach so the discography has cards to show.
    s.library = vec![
        artist_album_track(1, "Bach", "Cello Suites"),
        artist_album_track(2, "Bach", "Cello Suites"),
        artist_album_track(3, "Bach", "Goldberg"),
    ];
    s.route = Route::Artist;
    s.open_artist = Some("Bach".into());
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    rt.frame(0.0); // second frame: discography grid reads its committed width
    assert!(
        rt.find("artist-header").is_some(),
        "the circular hero renders"
    );
    assert!(
        rt.find("artist-top-songs").is_some(),
        "Top Songs section renders"
    );
    assert!(
        rt.find("artist-discography").is_some(),
        "Discography section renders"
    );
    assert!(
        rt.find("artist-disc-0").is_some(),
        "a discography album card renders"
    );
}

#[test]
fn discography_grid_list_toggle_switches_and_lists_navigate() {
    let mut s = State::new(PlayerHandle::recording());
    s.sidebar_collapsed = false;
    s.library = vec![
        artist_album_track(1, "Bach", "Cello Suites"),
        artist_album_track(2, "Bach", "Goldberg"),
    ];
    s.route = Route::Artist;
    s.open_artist = Some("Bach".into());
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1400.0, 900.0), env);
    rt.frame(0.0);
    rt.frame(0.0);
    // Default is grid: cards present, no rows.
    assert!(rt.find("artist-disc-0").is_some(), "grid cards by default");
    assert!(rt.find("artist-disc-row-0").is_none());
    // Switch to list.
    click(&mut rt, "disc-toggle-list");
    assert!(rt.state.discography_list, "toggle flips to list");
    // The list is a brand-new subtree (replacing the grid), so it enter-animates
    // from opacity 0; settle instantly so its rows are pickable (matches the
    // settle_all pattern used elsewhere in this module).
    rt.settle_all();
    rt.frame(0.0);
    assert!(rt.find("artist-disc-row-0").is_some(), "list rows render");
    assert!(rt.find("artist-disc-0").is_none(), "grid cards gone");
    // A list row opens the album (through the back-stack).
    click(&mut rt, "artist-disc-row-0");
    assert!(
        matches!(rt.state.route, Route::Album),
        "a list row opens the album"
    );
    assert_eq!(
        rt.state.open_album.as_ref().map(|r| r.name.as_str()),
        Some("Cello Suites")
    );
}

/// A discography album card opens that album's detail page.
#[test]
fn a_discography_card_opens_the_album() {
    let mut s = State::new(PlayerHandle::recording());
    s.sidebar_collapsed = false;
    s.library = vec![
        artist_album_track(1, "Bach", "Cello Suites"),
        artist_album_track(2, "Bach", "Goldberg"),
    ];
    s.route = Route::Artist;
    s.open_artist = Some("Bach".into());
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    rt.frame(0.0);
    click(&mut rt, "card-text"); // first disc card's title area (Cello Suites)
    assert!(
        matches!(rt.state.route, Route::Album),
        "a disc card opens the album"
    );
    assert_eq!(
        rt.state.open_album,
        Some(AlbumRef {
            key: crate::views::albums::test_album_key(Some("Cello Suites")),
            name: "Cello Suites".into(),
            album: None,
        }),
        "the card opens the album by identity, with its title as the fallback"
    );
}

#[test]
fn back_returns_to_where_you_came_from() {
    // Artist → (Discography) → Album → Back must return to the ARTIST, not the
    // hardcoded Albums parent.
    let mut s = State::new(PlayerHandle::recording());
    s.sidebar_collapsed = false;
    s.library = vec![
        artist_album_track(1, "Bach", "Cello Suites"),
        artist_album_track(2, "Bach", "Goldberg"),
    ];
    s.route = Route::Artists;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1400.0, 900.0), env);
    rt.frame(0.0);
    click(&mut rt, "card-text"); // open the artist (Bach), pushes Artists
    assert!(matches!(rt.state.route, Route::Artist));
    // The artist detail page is a brand-new subtree this frame, so its cards
    // enter-animate from opacity 0; settle instantly so the disc card below is
    // pickable (matches the settle_all pattern used elsewhere in this module).
    rt.settle_all();
    rt.frame(0.0);
    rt.frame(0.0);
    click(&mut rt, "card-text"); // first Discography album, pushes the artist
    assert!(
        matches!(rt.state.route, Route::Album),
        "a disc card opens the album"
    );
    // Same reason: the album detail page just mounted this frame.
    rt.settle_all();
    rt.frame(0.0);
    click(&mut rt, "detail-back"); // Back
    assert!(
        matches!(rt.state.route, Route::Artist),
        "back returns to the artist"
    );
    assert_eq!(rt.state.open_artist.as_deref(), Some("Bach"));
    // The artist detail page is remounted on the way back too.
    rt.settle_all();
    rt.frame(0.0);
    click(&mut rt, "detail-back"); // Back again
    assert!(
        matches!(rt.state.route, Route::Artists),
        "and then to the Artists list"
    );
}

#[test]
fn back_falls_back_to_the_parent_with_an_empty_stack() {
    let mut s = State::new(PlayerHandle::offline());
    s.route = Route::Album; // reached without history (e.g. deep link)
    go_back(&mut s);
    assert!(matches!(s.route, Route::Albums), "album → albums");
    s.route = Route::Genre;
    go_back(&mut s);
    assert!(matches!(s.route, Route::Genres), "genre → genres");
    s.route = Route::Playlist;
    go_back(&mut s);
    assert!(matches!(s.route, Route::Playlists), "playlist → playlists");
}

/// The sidebar offers a Playlists destination.
#[test]
fn sidebar_has_a_playlists_destination() {
    assert!(views::sidebar::NAV_DEFS.iter().any(|d| d.id == "playlists"));
}

/// Opening a playlist's detail page sets `route` + `open_playlist`; `go_back`
/// returns to the Playlists list. The playlist comes from a real on-disk
/// store (via `State::new`'s `PlaylistStore::load`) in the test thread's
/// own config dir.
#[test]
fn opening_a_playlist_sets_open_playlist_and_back_returns() {
    let _guard = config::use_test_config_dir();
    let mut store = playlists::PlaylistStore::load();
    let id = store.create("P");
    let mut s = State::new(PlayerHandle::offline());
    s.route = Route::Playlists; // as if opened from the Playlists list
    navigate_to(&mut s, Route::Playlist, None, None, None, Some(id));
    assert!(matches!(s.route, Route::Playlist));
    assert_eq!(s.open_playlist, Some(id));
    go_back(&mut s);
    assert!(matches!(s.route, Route::Playlists));
}

/// Partially-typed New-playlist text does not survive leaving the page
/// (via navigate_to, go_back, or a sidebar tab), but the playlist grid search
/// persists on back the same as `library_search` does.
#[test]
fn new_playlist_edit_fields_reset_but_the_search_persists() {
    let _guard = config::use_test_config_dir();
    let mut s = State::new(PlayerHandle::offline());
    s.route = Route::Playlists;
    s.playlist_new_buf = rune::TextEdit::new("half typed");
    s.playlist_search = rune::TextEdit::new("road");
    s.playlists_adding = true;
    navigate_to(&mut s, Route::Albums, None, None, None, None);
    assert_eq!(s.playlist_new_buf.text, "");
    assert_eq!(s.playlist_search.text, "road", "the grid search persists");
    assert!(!s.playlists_adding, "the New-playlist toggle resets");
    s.playlist_new_buf = rune::TextEdit::new("again");
    s.playlist_search = rune::TextEdit::new("focus");
    go_back(&mut s);
    assert_eq!(s.playlist_new_buf.text, "");
    assert_eq!(s.playlist_search.text, "focus");
}

/// A sidebar tab is a FRESH top-level entry: it clears ALL FIVE grid searches (and the
/// Albums filter + the browse back-stack), so no grid keeps a stale query. Previously only
/// albums/artists/genres were cleared, leaving Tracks and Playlists sticky even on a sidebar
/// click. Back-navigation still restores a grid's search; that path is `navigate_to`/
/// `go_back`, covered by `new_playlist_edit_fields_reset_but_the_search_persists`.
#[test]
fn a_sidebar_tab_clears_every_grid_search() {
    let _guard = config::use_test_config_dir();
    let mut s = State::new(PlayerHandle::offline());
    s.album_search = rune::TextEdit::new("a");
    s.artist_search = rune::TextEdit::new("b");
    s.genre_search = rune::TextEdit::new("c");
    s.genre_detail_search = rune::TextEdit::new("d");
    s.library_search = rune::TextEdit::new("e");
    s.playlist_search = rune::TextEdit::new("f");
    s.album_genre_filter.insert("Rock".to_string());
    // Something on the back-stack, so we can see it dropped.
    navigate_to(&mut s, Route::Album, None, None, None, None);

    navigate_top_level(&mut s, Route::Albums);

    assert_eq!(s.album_search.text, "", "albums grid search cleared");
    assert_eq!(s.artist_search.text, "", "artists grid search cleared");
    assert_eq!(s.genre_search.text, "", "genres grid search cleared");
    assert_eq!(
        s.genre_detail_search.text, "",
        "genre-detail search cleared"
    );
    assert_eq!(
        s.library_search.text, "",
        "Tracks search cleared (was sticky before)"
    );
    assert_eq!(
        s.playlist_search.text, "",
        "Playlists search cleared (was sticky before)"
    );
    assert!(
        s.album_genre_filter.is_empty(),
        "the Albums genre filter is cleared"
    );
    assert!(s.nav_history.is_empty(), "the browse back-stack is dropped");
    assert!(matches!(s.route, Route::Albums));
}

/// Forward navigation clears the DESTINATION route's saved scroll offset, so a detail page
/// opened fresh (and left again without scrolling) never inherits a previously-viewed
/// entity's scroll depth: detail routes (Genre/Album/Artist/Playlist) share ONE viewport key
/// in the offset registry. Back-navigation restores from the per-entry `NavEntry` snapshot,
/// not this registry, so it stays correct.
#[test]
fn forward_navigation_clears_the_destination_scroll_offset() {
    let _guard = config::use_test_config_dir();
    let mut s = State::new(PlayerHandle::offline());
    // Simulate having scrolled deep into one genre's track list.
    crate::scroll::record("genre-tracks-scroll", 500.0);
    assert_eq!(crate::scroll::offset("genre-tracks-scroll"), Some(500.0));
    // Opening another genre is forward navigation to Route::Genre (same shared key).
    navigate_to(
        &mut s,
        Route::Genre,
        None,
        None,
        Some("Jazz".to_string()),
        None,
    );
    assert_eq!(
        crate::scroll::offset("genre-tracks-scroll"),
        Some(0.0),
        "the destination opens at the top, not the previously-viewed genre's depth"
    );
}

/// The shared browse-page search is BOUNDED, not full-width: on a wide
/// window the search box caps at `SEARCH_MAX_W` rather than stretching edge
/// to edge (the user-reported "search shouldn't be full width"). Checked on
/// two pages that route through the shared `page_search_bar`.
#[test]
fn browse_search_is_bounded_not_full_width() {
    let _locale = config::use_test_locale("en");
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let cap = views::library::SEARCH_MAX_W;
    for (route, bar_key, box_key) in [
        (Route::Albums, "albums-search-bar", "albums-search-box"),
        (Route::Artists, "artists-search-bar", "artists-search-box"),
    ] {
        let mut s = populated_state();
        s.route = route;
        // A wide window so an unbounded search would stretch far past the cap.
        let mut rt = Runtime::new(s, view, (1280.0, 800.0), env);
        rt.frame(0.0);
        assert!(rt.find(bar_key).is_some(), "{bar_key} renders");
        let w = el_info(&rt, box_key).rect[2];
        assert!(
            w <= cap + 1.0,
            "{box_key} width {w} should be bounded to <= {cap} on a wide window"
        );
        assert!(
            w > 200.0,
            "{box_key} width {w} should still grow to a usable width"
        );
    }
}

/// The Albums/Artists grid search boxes persist across back-navigation, the
/// same convention `library_search` already follows: a `navigate_to` into a
/// detail page and then `go_back` keep the typed text. A sidebar tab switch
/// is a fresh start, though, and still clears both (the same nav-item
/// `on_press` that already clears `genre_search`/`playlist_new_buf`).
#[test]
fn albums_and_artists_search_persist_on_back_but_reset_on_sidebar() {
    let _guard = config::use_test_config_dir();
    let mut s = State::new(PlayerHandle::offline());
    s.route = Route::Albums;
    s.album_search = rune::TextEdit::new("crooked");
    s.artist_search = rune::TextEdit::new("pavement");
    navigate_to(&mut s, Route::Artists, None, None, None, None);
    assert_eq!(s.album_search.text, "crooked");
    assert_eq!(s.artist_search.text, "pavement");

    s.album_search = rune::TextEdit::new("again");
    s.artist_search = rune::TextEdit::new("again");
    go_back(&mut s);
    assert_eq!(s.album_search.text, "again");
    assert_eq!(s.artist_search.text, "again");

    // A sidebar tab switch clears both too (the same nav-item `on_press`
    // that already clears `genre_search`/`playlist_new_buf`).
    s.album_search = rune::TextEdit::new("once more");
    s.artist_search = rune::TextEdit::new("once more");
    s.sidebar_collapsed = false;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    click(&mut rt, "nav-genres");
    assert_eq!(rt.state.album_search.text, "");
    assert_eq!(rt.state.artist_search.text, "");
}

/// Back-navigation keeps the Albums search text AND the selected genre filter (the
/// user-requested "keep the filter that was selected ... but also search form value");
/// a sidebar switch still clears both.
#[test]
fn back_keeps_the_albums_search_and_genre_filter() {
    let _guard = config::use_test_config_dir();
    let mut s = State::new(PlayerHandle::offline());
    s.route = Route::Albums;
    s.album_search = rune::TextEdit::new("jazz");
    s.album_genre_filter.insert("Jazz".into());
    navigate_to(&mut s, Route::Album, None, None, None, None);
    assert_eq!(
        s.album_search.text, "jazz",
        "search survives into the detail"
    );
    assert!(
        !s.album_genre_filter.is_empty(),
        "the genre filter survives into the detail"
    );
    go_back(&mut s);
    assert_eq!(s.album_search.text, "jazz", "back keeps the Albums search");
    assert!(
        !s.album_genre_filter.is_empty(),
        "back keeps the genre filter"
    );
}

/// With more than five tracks, Show more expands the Top-Songs list.
#[test]
fn show_more_expands_top_songs() {
    let mut s = State::new(PlayerHandle::recording());
    s.sidebar_collapsed = false;
    s.library = (1..=7)
        .map(|i| artist_album_track(i, "Bach", "Cello Suites"))
        .collect();
    s.route = Route::Artist;
    s.open_artist = Some("Bach".into());
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    // Only the first five tracks show (ids 1..=5); the sixth row (id 6) is hidden.
    assert!(rt.find("track-5").is_some(), "the fifth track shows");
    assert!(rt.find("track-6").is_none(), "the sixth is collapsed");
    assert!(
        rt.find("artist-top-toggle").is_some(),
        "a Show more toggle renders"
    );
    click(&mut rt, "artist-top-toggle");
    assert!(rt.state.artist_top_expanded, "the toggle expands Top Songs");
    assert!(
        rt.find("track-6").is_some(),
        "the sixth track shows once expanded"
    );
}

fn artist_album_track(id: u32, artist: &str, album: &str) -> soul_player_host::TrackView {
    soul_player_host::TrackView {
        id,
        title: Some(format!("T{id}")),
        artist: Some(artist.into()),
        album: Some(album.into()),
        genre: Some("Rock".into()),
        duration_secs: 1.0,
        remote_source: None,
        original_date: 0,
        release_date: 0,
        loudness: None,
        format: None,
        album_key: crate::views::albums::test_album_key(Some(album)),
        ..Default::default()
    }
}

/// The sidebar offers a Genres nav entry, and pressing it switches the route
/// to the Genres page.
#[test]
fn the_sidebar_offers_a_genres_nav_item_that_switches_route() {
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    assert!(
        rt.find("nav-genres").is_some(),
        "the Genres nav item renders"
    );
    click(&mut rt, "nav-genres");
    assert!(
        matches!(rt.state.route, Route::Genres),
        "pressing the nav item switches to the Genres page"
    );
}

/// Clicking a genre tile opens that genre's detail page (and issues no
/// playback), the library grouped by genre, first-seen order.
#[test]
fn clicking_a_genre_opens_the_detail_page() {
    let mut s = State::new(PlayerHandle::recording());
    s.sidebar_collapsed = false;
    s.library = vec![genre_track(1, "Rock"), genre_track(2, "Jazz")];
    s.route = Route::Genres;
    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    click(&mut rt, "genre-tile-0"); // the first grouped genre (Rock)
    assert!(
        matches!(rt.state.route, Route::Genre),
        "the row opens the genre detail page"
    );
    assert_eq!(rt.state.open_genre.as_deref(), Some("Rock"));
    assert!(
        rt.state.host.recorded_commands().is_empty(),
        "opening a genre does not start playback"
    );
}

/// The genre detail page lists the genre's tracks, with a Play All that plays
/// them from the top and a back link.
#[test]
fn the_genre_detail_lists_tracks_with_play_all_and_back() {
    let mut s = State::new(PlayerHandle::recording());
    s.sidebar_collapsed = false;
    s.library = vec![
        genre_track(1, "Rock"),
        genre_track(2, "Rock"),
        genre_track(3, "Jazz"),
    ];
    s.route = Route::Genre;
    s.open_genre = Some("Rock".into());
    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    assert!(
        rt.find("genre-header").is_some(),
        "the detail header renders"
    );
    assert!(rt.find("detail-back").is_some(), "a back link renders");
    assert!(
        rt.find("track-1").is_some(),
        "the genre's tracks are listed (shared track row, keyed by id)"
    );
    assert!(
        rt.find("track-cover-1").is_some(),
        "genre rows show the 32px cover thumbnail (full Tracks-table parity)"
    );
    click(&mut rt, "genre-play-all");
    assert_eq!(
        rt.state.host.recorded_commands(),
        vec![
            Command::ClearQueue,
            Command::PlayContext {
                ids: vec![1, 2],
                start: 0
            }
        ],
        "Play All plays only this genre's tracks, from the top"
    );
}

/// The genre hero shows a generated cover (seeded from the genre name), not the old
/// muted music-note icon tile. The generated cover fills the full `DETAIL_COVER`
/// square (176); the icon tile was a smaller 120 box, so the drawn width distinguishes
/// the two without peeking at pixels.
#[test]
fn the_genre_hero_shows_a_generated_cover_not_an_icon_tile() {
    let mut s = State::new(PlayerHandle::recording());
    s.sidebar_collapsed = false;
    s.library = vec![genre_track(1, "Rock"), genre_track(2, "Rock")];
    s.route = Route::Genre;
    s.open_genre = Some("Rock".into());
    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    let (rect, _) = rt
        .presented("genre-cover")
        .expect("the genre hero renders a cover");
    assert!(
        rect[2] > 150.0,
        "the genre hero shows the full-size generated cover (176), not the 120 icon tile (drawn width {})",
        rect[2]
    );
}

#[test]
fn genre_in_page_search_filters_the_track_list() {
    let mut s = State::new(PlayerHandle::recording());
    s.sidebar_collapsed = false;
    // Two tracks with distinct titles in the one genre.
    s.library = vec![
        soul_player_host::TrackView {
            id: 1,
            title: Some("Blue".into()),
            artist: Some("A".into()),
            album: Some("Alb".into()),
            genre: Some("Jazz".into()),
            duration_secs: 1.0,
            remote_source: None,
            original_date: 0,
            release_date: 0,
            loudness: None,
            format: None,
            album_key: crate::views::albums::test_album_key(Some("Alb")),
            ..Default::default()
        },
        soul_player_host::TrackView {
            id: 2,
            title: Some("Green".into()),
            artist: Some("A".into()),
            album: Some("Alb".into()),
            genre: Some("Jazz".into()),
            duration_secs: 1.0,
            remote_source: None,
            original_date: 0,
            release_date: 0,
            loudness: None,
            format: None,
            album_key: crate::views::albums::test_album_key(Some("Alb")),
            ..Default::default()
        },
    ];
    s.route = Route::Genre;
    s.open_genre = Some("Jazz".into());
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(rt.find("genre-search").is_some(), "the search box renders");
    assert!(
        rt.find("track-1").is_some() && rt.find("track-2").is_some(),
        "both tracks show"
    );
    // Type a query that matches only "Blue" (track 1).
    rt.update(|st: &mut State, _tx: &mut Tx| st.genre_detail_search = rune::TextEdit::new("blue"));
    rt.frame(0.0);
    assert!(rt.find("track-1").is_some(), "the match stays");
    assert!(
        rt.find("track-2").is_none(),
        "the non-match is filtered out"
    );
}

/// Toggling the shared Tracks loudness sort reorders the genre's track list, the same
/// control and state the Tracks page uses. Two tracks whose DR order differs from their
/// base (title) order must swap top-to-bottom when DR sort turns on.
#[test]
fn toggling_the_loudness_sort_reorders_the_genre_list() {
    fn dr_track(id: u32, title: &str, dr: f32) -> soul_player_host::TrackView {
        soul_player_host::TrackView {
            id,
            title: Some(title.into()),
            artist: Some("A".into()),
            album: Some("Alb".into()),
            genre: Some("Jazz".into()),
            duration_secs: 1.0,
            loudness: Some(soul_player_host::TrackLoudness {
                integrated_lufs: -14.0,
                lra: 5.0,
                true_peak_dbtp: -1.0,
                plr: 8.0,
                dr,
            }),
            album_key: crate::views::albums::test_album_key(Some("Alb")),
            ..Default::default()
        }
    }
    let mut s = State::new(PlayerHandle::recording());
    s.sidebar_collapsed = false;
    s.show_loudness_columns = true;
    // Base (title) order is track 1 ("Aaa") then track 2 ("Bbb"); DR order is the
    // reverse (track 2 has the higher DR, so it sorts first under DR).
    s.library = vec![dr_track(1, "Aaa", 6.0), dr_track(2, "Bbb", 14.0)];
    s.route = Route::Genre;
    s.open_genre = Some("Jazz".into());
    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);

    // Row order top-to-bottom, read by each row's vertical position.
    let order = |rt: &Runtime<State>| -> Vec<u32> {
        let mut rows: Vec<(f32, u32)> = [1u32, 2]
            .iter()
            .filter_map(|&id| rt.find(&format!("track-{id}")).map(|(_, y)| (y, id)))
            .collect();
        rows.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
        rows.into_iter().map(|(_, id)| id).collect()
    };
    assert_eq!(order(&rt), vec![1, 2], "base order follows the title axis");

    // Turn on the DR sort, the way `set_loudness_sort` does: record it AND physically
    // re-sort the library (its `host.views_by` re-fetch is skipped here since this
    // headless handle has no scanned library to re-fetch). The genre list then
    // reorders exactly as the Tracks page does.
    rt.update(|st: &mut State, _tx: &mut Tx| {
        st.loudness_sort = Some(LoudnessKey::Dr);
        sort_by_loudness(&mut st.library, LoudnessKey::Dr);
    });
    rt.settle_all();
    rt.frame(0.0);
    rt.frame(0.0);
    let sorted_ids = rt.state.visible_genre_tracks("Jazz", &[2, 1], "").1;
    assert_eq!(
        &*sorted_ids,
        &[2, 1],
        "visible_genre_tracks returns the genre in DR order (track 2 first)"
    );
    assert_eq!(
        order(&rt),
        vec![2, 1],
        "DR sort puts the higher-DR track (2) first"
    );
}

// ── Configurable navigation + Home ───────────────────────────────────────

#[test]
fn the_sidebar_offers_a_home_nav_item_by_default() {
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    s.nav_hidden = Vec::new();
    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    assert!(
        rt.find("nav-home").is_some(),
        "Home is a nav item, shown by default"
    );
}

/// At rest a hidden nav item is fully collapsed away (reveal progress 0), not
/// rendered at all; shown items remain.
#[test]
fn a_hidden_nav_item_is_absent_at_rest() {
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    s.nav_hidden = vec!["artists".into(), "home".into()];
    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    // A hidden item stays mounted (so toggling it never runs Rune's removal
    // animation) but collapsed to 0×0 and fully transparent, so nothing of it
    // shows. It is still in the element tree, so test visibility by opacity.
    let visible = |rt: &Runtime<State>, key: &str| {
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some(key) && e.opacity > 0.01)
    };
    assert!(!visible(&rt, "nav-artists"), "a hidden item is invisible");
    assert!(!visible(&rt, "nav-home"));
    assert!(visible(&rt, "nav-albums"), "shown items remain");
    assert!(visible(&rt, "nav-library"));
}

#[test]
fn toggling_navigation_in_settings_hides_the_item_and_persists() {
    // Redirect config to a scratch dir so the real user config is untouched.
    let _config_guard = config::use_test_config_dir();

    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    s.route = Route::Settings;
    // Start from a known nav state (we assert the default, then the toggle).
    s.nav_hidden.clear();
    // A tall window so the whole Settings column (Appearance, Behavior, Navigation,
    // Language) fits above the fold: `click` presses at the element's position, so the
    // Navigation card's toggle must not be scrolled off-screen. The Appearance card has
    // grown over time (album-year, loudness, artist-grouping toggles), which at the old
    // 720 px height pushed the Navigation card below the clickable area.
    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 2000.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    let visible = |rt: &Runtime<State>, key: &str| {
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some(key) && e.opacity > 0.01)
    };
    assert!(rt.state.nav_visible("albums"), "albums shown by default");
    assert!(visible(&rt, "nav-albums"));
    click(&mut rt, "nav-toggle-albums");
    assert!(!rt.state.nav_visible("albums"), "the toggle hides albums");
    assert!(
        config::load_nav_hidden().iter().any(|h| h == "albums"),
        "the choice persists to (the test) config"
    );
    // Once hidden, the row collapses and fades to transparent (the accessor
    // reports 0 for a hidden item, so it reads invisible even without the poll).
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
    assert!(
        !visible(&rt, "nav-albums"),
        "the hidden item is no longer drawn once the reveal finishes"
    );
}

/// The inline profile-rename editor commits on blur. Start a rename, type a new
/// name, then let the field lose focus (click away, or Escape) WITHOUT pressing
/// Enter: the poll's blur-commit applies the typed name and closes the editor,
/// rather than stranding the field open (which also locked the profile switcher
/// away and dropped the edit). Mirrors the eq_edit / dsp_rename blur guarantees.
#[test]
fn profile_rename_commits_on_blur_instead_of_stranding_the_field() {
    let _g = config::use_test_config_dir();
    let mut s = State::new(PlayerHandle::offline());
    start_profile_rename(&mut s);
    assert!(s.profile_rename.is_some(), "the rename editor opens");
    // Type a new name, then blur the field (focus lost) without pressing Enter.
    s.profile_rename_buf = rune::TextEdit::new("Live Mix");
    s.profile_rename_buf.focused = false;

    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    // Runtime::new doesn't wire the app poll; attach it so the blur-commit runs.
    rt.poll = Some(spectrum_poll);
    rt.frame(0.0);

    assert!(
        rt.state.profile_rename.is_none(),
        "blur closes the rename editor instead of leaving it stranded open"
    );
    assert_eq!(
        rt.state.profile_set.active().map(|p| p.name.as_str()),
        Some("Live Mix"),
        "the typed name was committed on blur, not dropped"
    );
}

/// Hiding a nav item plays a *sequential* reveal driven by the poll: first the
/// label fades while the row keeps full height (nothing below reflows), THEN,
/// once it's invisible, the height collapses, and finally the row leaves.
#[test]
fn hiding_a_nav_item_fades_then_collapses_then_leaves() {
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    s.nav_hidden.clear();
    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    // The reveal is driven by the app poll (it advances `nav_reveal` each frame);
    // `Runtime::new` doesn't wire it, so attach it here to exercise the real,
    // frame-by-frame fade+collapse rather than an instant visibility flip.
    rt.poll = Some(spectrum_poll);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    // The row stays mounted throughout (stable structure), so read its height and
    // opacity straight off `nav-albums`: full height + opacity while fading, then
    // 0 height + transparent once collapsed. The queue below is the witness that
    // the collapsed space actually closes without overlapping it.
    let albums = |rt: &Runtime<State>| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("nav-albums"))
            .map(|e| (e.rect[3], e.opacity))
    };
    let queue_y = |rt: &Runtime<State>| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("queue"))
            .map(|e| e.rect[1])
            .expect("the queue section renders")
    };
    let (open_h, _) = albums(&rt).expect("albums starts open");
    assert!(open_h > 20.0, "open to full height, got {open_h}");
    let y_open = queue_y(&rt);

    rt.update(|s, _tx| s.nav_hidden = vec!["albums".into()]);
    // Phase 1 (a couple frames in): the label is FADING, opacity down, but the
    // row keeps its full height, so the queue has barely moved (the collapse
    // that would pull it up hasn't started, the fade goes first).
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    let (h, op) = albums(&rt).expect("still present while fading");
    assert!(op < 1.0, "label is fading, opacity {op}");
    assert!(
        (h - open_h).abs() < 1.0,
        "row keeps full height while fading, got {h} (open {open_h})"
    );
    assert!(
        (y_open - queue_y(&rt)).abs() < views::sidebar::NAV_ITEM_H * 0.5,
        "queue hasn't yet glided up a full row, the fade precedes the collapse"
    );
    // Phases 2+3: let it finish, the label leaves, and only now has the queue
    // glided up a whole row into the collapsed space.
    for _ in 0..60 {
        rt.frame(1.0 / 60.0);
    }
    let (_, end_op) = albums(&rt).expect("row stays mounted (stable structure)");
    assert!(
        end_op < 0.01,
        "fully hidden → transparent, opacity {end_op}"
    );
    // The collapse lives on the reveal wrapper (the button keeps its intrinsic
    // height, clipped); the wrapper is what drives to 0.
    let reveal_h = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("nav-albums-reveal"))
        .map(|e| e.rect[3])
        .expect("reveal wrapper stays mounted");
    assert!(
        reveal_h < 2.0,
        "fully hidden → collapsed, wrapper height {reveal_h}"
    );
    assert!(
        queue_y(&rt) < y_open - views::sidebar::NAV_ITEM_H * 0.5,
        "queue glided up into the collapsed space ({} → {})",
        y_open,
        queue_y(&rt)
    );
}

/// Home composes the hero's Play-all over the Recently-Played, genre-discovery, and
/// crate-digging shelves. The album-preview grid this test used to exercise is gone:
/// Bento Home (SP3) replaces it with those sections (and the "For you" band was later
/// dropped in favour of the Recently-Played shelf at the top).
#[test]
fn the_home_page_offers_play_all_and_the_bento_sections() {
    let mut s = State::new(PlayerHandle::recording());
    s.sidebar_collapsed = false;
    s.library = vec![album_track(1, "T1"), album_track(2, "T2")];
    s.route = Route::Home;
    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    assert!(rt.find("home-play-all").is_some(), "Home offers Play all");
    assert!(
        rt.find("home-genre-disc").is_some(),
        "Home composes the genre-discovery section"
    );
    assert!(
        rt.find("home-crate").is_some(),
        "Home composes the crate-digging section"
    );
    click(&mut rt, "home-play-all");
    assert_eq!(
        rt.state.host.recorded_commands(),
        vec![
            Command::ClearQueue,
            Command::PlayContext {
                ids: vec![1, 2],
                start: 0
            }
        ],
        "Play all plays the whole library from the top"
    );
}

/// Home's genre-discovery and crate-digging sections are Spotify-style horizontal
/// filmstrips: each lays its album cards out in a single row that scrolls
/// horizontally (`El::scroll_x`) when they overflow the pane, instead of wrapping
/// to the responsive column count the featured band uses. Asserted on the
/// viewport's scroll axes so a regression back to a wrapping grid is caught, and so
/// the `horizontal_overflows` net's horizontal-scroll exemption stays earned.
#[test]
fn home_genre_and_crate_sections_are_horizontal_shelves() {
    let mut s = State::new(PlayerHandle::offline());
    seed_demo_library(&mut s);
    s.route = Route::Home;
    let mut rt = Runtime::new(
        s,
        view,
        (1200.0, 900.0),
        Env {
            system_dark: true,
            scale: 1.0,
        },
    );
    rt.frame(0.0);
    rt.frame(0.0);
    let els = rt.elements();
    let shelf = |key: &str| els.iter().find(|e| e.key.as_deref() == Some(key));

    let crate_shelf = shelf("home-crate-shelf").expect("crate-digging renders a shelf");
    assert!(
        crate_shelf.scroll_axes[0] && !crate_shelf.scroll_axes[1],
        "the crate-digging shelf must scroll horizontally only (axes {:?})",
        crate_shelf.scroll_axes
    );
    // The genre shelf is present whenever the rolled genre has albums (it does for the
    // seeded demo library); guard anyway so a future pick change can't flake this.
    if let Some(genre_shelf) = shelf("home-genre-shelf") {
        assert!(
            genre_shelf.scroll_axes[0] && !genre_shelf.scroll_axes[1],
            "the genre-discovery shelf must scroll horizontally only (axes {:?})",
            genre_shelf.scroll_axes
        );
    }
    // The Recently-Played shelf is history-driven: with no recorded plays (this
    // offline harness records none) it stays hidden, so the band's history nudge is
    // the single prompt rather than an empty shelf.
    assert!(
        shelf("home-recents-shelf").is_none(),
        "the recents shelf must be hidden when there is no listening history"
    );
}

/// Clicking the card body (its title/artist area, not the play button) opens
/// the album's detail page and issues no playback command, the old app's
/// MediaCard navigate-on-body-click.
#[test]
fn clicking_the_album_card_body_opens_the_detail_page() {
    let mut s = State::new(PlayerHandle::recording());
    s.sidebar_collapsed = false;
    s.library = vec![album_track(1, "T1"), album_track(2, "T2")];
    s.route = Route::Albums;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    click(&mut rt, "card-text"); // the title/artist area, not the play button
    assert!(
        matches!(rt.state.route, Route::Album),
        "the card body opens the album detail page"
    );
    assert_eq!(
        rt.state.open_album.as_ref().map(|r| r.name.as_str()),
        Some("Alb")
    );
    assert!(
        rt.state.host.recorded_commands().is_empty(),
        "navigating does not start playback"
    );
}

/// Clicking the small play button plays the album and does NOT navigate, the
/// counterpart to the body click.
#[test]
fn clicking_the_card_play_button_plays_without_navigating() {
    let mut s = State::new(PlayerHandle::recording());
    s.sidebar_collapsed = false;
    s.library = vec![album_track(1, "T1"), album_track(2, "T2")];
    s.route = Route::Albums;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    click(&mut rt, "play-btn");
    assert_eq!(
        rt.state.host.recorded_commands(),
        vec![
            Command::ClearQueue,
            Command::PlayContext {
                ids: vec![1, 2],
                start: 0
            }
        ],
        "the play button plays the album"
    );
    assert!(
        matches!(rt.state.route, Route::Albums),
        "the play button does not navigate"
    );
}

/// The album detail page lists the album's tracks (click plays from that
/// position), a Play button, and a back link to the grid.
#[test]
fn the_album_detail_page_lists_tracks_with_play_and_back() {
    let mut s = State::new(PlayerHandle::recording());
    s.sidebar_collapsed = false;
    s.library = vec![album_track(1, "T1"), album_track(2, "T2")];
    s.route = Route::Album;
    s.open_album = Some(AlbumRef::by_name("Alb"));
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(
        rt.find("album-header").is_some(),
        "the detail header renders"
    );
    assert!(rt.find("album-play-all").is_some(), "a Play-all button");
    assert!(rt.find("detail-back").is_some(), "a back link");
    assert!(
        rt.find("track-1").is_some() && rt.find("track-2").is_some(),
        "both album tracks are listed (shared track row, keyed by id)"
    );
    assert!(
        rt.find("track-cover-1").is_none(),
        "album-detail rows show no cover thumbnail (the album art is the hero)"
    );
    click(&mut rt, "track-2");
    assert_eq!(
        rt.state.host.recorded_commands(),
        vec![
            Command::ClearQueue,
            Command::PlayContext {
                ids: vec![1, 2],
                start: 1
            }
        ],
        "clicking a track plays the album from that position"
    );
    click(&mut rt, "detail-back");
    assert!(
        matches!(rt.state.route, Route::Albums),
        "back returns to the albums grid"
    );
}

/// The album detail page's track rows share the one `views::track_row`
/// with the main track list, so a track carrying a remote source
/// (`TrackView::remote_source == Some(host)`) must show the SAME subtle
/// cloud badge and hover tooltip ([`El::help`]) there too, not just in
/// the flat library view and the now-playing line; a local track in the
/// same album shows none.
#[test]
fn the_album_detail_page_shows_the_remote_badge_for_a_remote_track() {
    let _locale = config::use_test_locale("en");
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    s.library = vec![
        soul_player_host::TrackView {
            id: 1,
            title: Some("Streamed".into()),
            artist: Some("A".into()),
            album: Some("Alb".into()),
            genre: Some("Rock".into()),
            duration_secs: 1.0,
            remote_source: Some("listen.home.lan".into()),
            original_date: 0,
            release_date: 0,
            loudness: None,
            format: None,
            album_key: crate::views::albums::test_album_key(Some("Alb")),
            ..Default::default()
        },
        soul_player_host::TrackView {
            id: 2,
            title: Some("OnDisk".into()),
            artist: Some("A".into()),
            album: Some("Alb".into()),
            genre: Some("Rock".into()),
            duration_secs: 1.0,
            remote_source: None,
            original_date: 0,
            release_date: 0,
            loudness: None,
            format: None,
            album_key: crate::views::albums::test_album_key(Some("Alb")),
            ..Default::default()
        },
    ];
    s.route = Route::Album;
    s.open_album = Some(AlbumRef::by_name("Alb"));
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    let badge_visible = |rt: &Runtime<State>, key: &str| {
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some(key) && e.opacity > 0.01)
    };
    assert!(
        badge_visible(&rt, "track-remote-1"),
        "a remote track's album-detail row should show the remote badge"
    );
    assert!(
        !badge_visible(&rt, "track-remote-2"),
        "a local track's album-detail row should not show a remote badge"
    );
    let help = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("track-remote-1"))
        .and_then(|e| e.help);
    assert_eq!(
        help.as_deref(),
        Some("Streams from listen.home.lan"),
        "the album-detail remote badge's tooltip should name the source host"
    );
}

/// The album detail page's "Play All" pill plays the album from the top.
#[test]
fn the_album_detail_play_all_plays_from_the_top() {
    let mut s = State::new(PlayerHandle::recording());
    s.sidebar_collapsed = false;
    s.library = vec![album_track(1, "T1"), album_track(2, "T2")];
    s.route = Route::Album;
    s.open_album = Some(AlbumRef::by_name("Alb"));
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    click(&mut rt, "album-play-all");
    assert_eq!(
        rt.state.host.recorded_commands(),
        vec![
            Command::ClearQueue,
            Command::PlayContext {
                ids: vec![1, 2],
                start: 0
            }
        ],
        "Play All plays the album from the top"
    );
}

/// The album detail header's Play-All pill plays the album from the top.
#[test]
fn the_album_detail_play_all_plays_the_album() {
    let mut s = State::new(PlayerHandle::recording());
    s.sidebar_collapsed = false;
    s.library = vec![album_track(1, "T1"), album_track(2, "T2")];
    s.route = Route::Album;
    s.open_album = Some(AlbumRef::by_name("Alb"));
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(rt.find("album-header").is_some(), "the shared hero renders");
    assert!(rt.find("album-cover").is_some(), "the hero cover renders");
    click(&mut rt, "album-play-all");
    assert_eq!(
        rt.state.host.recorded_commands(),
        vec![
            Command::ClearQueue,
            Command::PlayContext {
                ids: vec![1, 2],
                start: 0
            }
        ],
        "Play All plays the album from the top"
    );
}

/// Clicking the row of the track that is already playing toggles pause/resume
/// (the old app's TrackList current-row control), rather than restarting it.
#[test]
fn clicking_the_now_playing_track_row_toggles_pause() {
    let mut s = State::new(PlayerHandle::recording());
    s.sidebar_collapsed = false;
    s.library = vec![album_track(1, "T1"), album_track(2, "T2")];
    s.now_playing_id = Some(1);
    s.playing = true;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    // Click the leading number cell: a non-link part of the row (the artist/album names are
    // navigable links now), so this exercises the row's own play/pause press.
    click(&mut rt, "track-num-1"); // the current track's row
    assert_eq!(
        rt.state.host.recorded_commands(),
        vec![Command::TogglePlay],
        "re-clicking the playing row pauses, not restarts"
    );
}

/// Clicking a different track's row plays the library from that track.
#[test]
fn clicking_a_non_playing_track_row_plays_it() {
    let mut s = State::new(PlayerHandle::recording());
    s.sidebar_collapsed = false;
    s.library = vec![album_track(1, "T1"), album_track(2, "T2")];
    s.now_playing_id = Some(1);
    s.playing = true;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    // The leading number cell is a non-link part of the row (artist/album names navigate now).
    click(&mut rt, "track-num-2"); // not the current track
    assert_eq!(
        rt.state.host.recorded_commands(),
        vec![
            Command::ClearQueue,
            Command::PlayContext {
                ids: vec![1, 2],
                start: 1
            }
        ],
        "clicking another row plays the library from that track"
    );
}

/// The speaker icon sends `ToggleMute`; the backend owns the mute state and
/// the pre-mute level (the mute *rules* are unit-tested in the backend's
/// `VolumeState`). The UI just dispatches the command and reflects `Tick.muted`.
#[test]
fn the_speaker_icon_sends_toggle_mute() {
    let mut s = State::new(PlayerHandle::recording());
    s.sidebar_collapsed = false;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    click(&mut rt, "volume-mute");
    assert_eq!(
        rt.state.host.recorded_commands(),
        vec![Command::ToggleMute],
        "the speaker icon toggles mute via the backend"
    );
}

/// While muted the volume bar reads 0 (the old app's `displayVolume`), even
/// though the backend preserves the real level. Measured off the volume
/// slider's own thumb position (now uniquely keyed `volume-knob`).
#[test]
fn a_muted_volume_bar_reads_zero_while_an_unmuted_one_reads_the_level() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let knob_fraction = |muted: bool| -> f32 {
        let mut s = State::new(PlayerHandle::recording());
        s.sidebar_collapsed = false;
        s.volume = 0.8;
        s.muted = muted;
        let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
        for _ in 0..3 {
            rt.frame(0.0); // let the slider read back its own laid-out width
        }
        let ([kx, _, _, _], _) = rt.presented("volume-knob").expect("volume knob");
        let ([tx, _, tw, _], _) = rt.presented("volume-track").expect("volume track");
        (kx - tx) / tw
    };
    assert!(
        knob_fraction(true) < 0.15,
        "a muted volume bar reads ~0 (got {:.2})",
        knob_fraction(true)
    );
    assert!(
        knob_fraction(false) > 0.6,
        "an unmuted 0.8 bar reads high (got {:.2})",
        knob_fraction(false)
    );
}

/// The volume fill is the value fraction of the FULL track: it reaches the track's
/// right edge at maximum (no muted gap) and is empty at minimum. Guards #701, where a
/// knob-center-relative fill stopped a knob-radius short of the edge at max.
#[test]
fn the_volume_fill_reaches_the_edge_at_max_and_is_empty_at_min() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let fill_and_track = |vol: f32| -> (f32, f32) {
        let mut s = State::new(PlayerHandle::recording());
        s.sidebar_collapsed = false;
        s.volume = vol;
        s.muted = false;
        let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
        for _ in 0..3 {
            rt.frame(0.0); // let the slider read back its own laid-out width
        }
        let ([_, _, fw, _], _) = rt.presented("volume-fill").expect("volume fill");
        let ([_, _, tw, _], _) = rt.presented("volume-track").expect("volume track");
        (fw, tw)
    };
    let (fw_max, tw) = fill_and_track(1.0);
    assert!(
        (fw_max - tw).abs() <= 2.0,
        "at max the fill ({fw_max:.1}) fills the whole track ({tw:.1}), no right-side gap"
    );
    let (fw_min, _) = fill_and_track(0.0);
    assert!(fw_min <= 2.0, "at min the fill ({fw_min:.1}) is empty");
}

/// Clicking the now-playing title/artist opens that track's album detail page
/// (the old app's TrackInfo navigates to the album).
#[test]
fn clicking_the_now_playing_track_opens_its_album() {
    let mut s = State::new(PlayerHandle::recording());
    s.sidebar_collapsed = false;
    s.library = vec![album_track(1, "T1"), album_track(2, "T2")]; // album "Alb"
    s.now_playing_id = Some(1);
    s.playing = true;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    click(&mut rt, "now-playing-text");
    assert!(
        matches!(rt.state.route, Route::Album),
        "the now-playing title opens its album"
    );
    assert_eq!(
        rt.state.open_album.as_ref().map(|r| r.name.as_str()),
        Some("Alb")
    );
}

/// The now-playing title line shows the remote badge when the current track
/// streams from a remote source (`TrackView::remote_source`), the one spot
/// outside the track lists where the badge cleanly fits, since
/// `now_playing_row` already carries the real `TrackView` the Inc-3 marker
/// lives on. The badge's hover tooltip ([`El::help`]) names that source.
#[test]
fn now_playing_shows_the_remote_badge_for_a_remote_track() {
    let _locale = config::use_test_locale("en");
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    s.library = vec![soul_player_host::TrackView {
        id: 1,
        title: Some("Streamed".into()),
        artist: Some("A".into()),
        album: None,
        genre: Some("Rock".into()),
        duration_secs: 1.0,
        remote_source: Some("listen.home.lan".into()),
        original_date: 0,
        release_date: 0,
        loudness: None,
        format: None,
        album_key: 0,
        ..Default::default()
    }];
    s.now_playing_id = Some(1);
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    let badge = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("track-remote-1") && e.opacity > 0.01);
    assert!(
        badge.is_some(),
        "the now-playing line should show the remote badge for a remote track"
    );
    assert_eq!(
        badge.unwrap().help.as_deref(),
        Some("Streams from listen.home.lan"),
        "the badge's hover tooltip should name the remote source"
    );
}

// ── Settings → Updates ───────────────────────────────────────────────────

fn updates_rt(status: updater::UpdateStatus, supported: bool) -> Runtime<State> {
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::Updates;
    s.update.supported = supported;
    s.update.status = status;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    rt
}

fn found(version: &str, notes: Option<&str>) -> update::Found {
    update::Found {
        version: version.into(),
        notes: notes.map(str::to_string),
        switch_to_native: false,
    }
}

#[test]
fn settings_rail_opens_the_updates_page() {
    let _locale = config::use_test_locale("en");
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::Appearance;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(rt.find("updates").is_none(), "not on the Appearance page");
    click(&mut rt, "cat-updates");
    assert_eq!(rt.state.settings_tab, SettingsTab::Updates);
    for key in [
        "updates",
        "update-status",
        "automatic-updates",
        "auto-check-toggle",
        "auto-install-toggle",
    ] {
        assert!(rt.find(key).is_some(), "Updates page shows {key}");
    }
    click(&mut rt, "cat-about");
    assert!(rt.find("about").is_some() && rt.find("install-update").is_none());
}

#[test]
fn updates_page_offers_check_now_but_no_install_until_an_update_is_found() {
    let _locale = config::use_test_locale("en");
    let rt = updates_rt(updater::UpdateStatus::UpToDate, true);
    assert!(
        rt.find("check-updates").is_some(),
        "Check Now is always on offer"
    );
    assert!(rt.find("install-update").is_none(), "nothing to install");
    assert!(rt.find("update-notes").is_none());
}

#[test]
fn updates_page_offers_install_and_notes_when_an_update_is_found() {
    let _locale = config::use_test_locale("en");
    let rt = updates_rt(
        updater::UpdateStatus::Available(found("9.9.9", Some("Faster scans."))),
        true,
    );
    assert!(
        rt.find("install-update").is_some(),
        "a found update offers Install & Restart"
    );
    assert!(
        rt.find("update-notes").is_some(),
        "its release notes are shown"
    );
    assert!(rt.find("check-updates").is_some());
    // A downloaded-for-quit update can still be installed right away.
    let rt = updates_rt(updater::UpdateStatus::Ready(found("9.9.9", None)), true);
    assert!(rt.find("install-update").is_some());
    assert!(
        rt.find("update-notes").is_none(),
        "no notes, no notes panel"
    );
}

#[test]
fn updates_page_hides_its_actions_while_busy() {
    let _locale = config::use_test_locale("en");
    for status in [
        updater::UpdateStatus::Checking,
        updater::UpdateStatus::Downloading(found("9.9.9", None)),
        updater::UpdateStatus::Restarting("9.9.9".into()),
    ] {
        let rt = updates_rt(status.clone(), true);
        assert!(
            rt.find("check-updates").is_none() && rt.find("install-update").is_none(),
            "no double-starts while {status:?}"
        );
    }
}

/// A download shows a determinate bar, its size and speed, and the page
/// still fits in every locale at a roomy and a cramped window. Without a
/// known size there's no fill to fake.
#[test]
fn updates_page_shows_download_progress_in_every_locale() {
    let _locale = config::use_test_locale("en");
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut failures = Vec::new();
    for viewport in [(1100.0_f32, 720.0_f32), (900.0, 640.0)] {
        for &loc in LOCALES {
            let mut s = settings_state(&[], &[]);
            s.settings_tab = SettingsTab::Updates;
            s.update.supported = true;
            scene_settings_updates_downloading(&mut s);
            apply_locale(loc);
            let mut rt = Runtime::new(s, view, viewport, env);
            rt.frame(0.0);
            for key in [
                "update-progress-bar",
                "update-progress-fill",
                "update-progress-size",
                "update-progress-detail",
            ] {
                if rt.find(key).is_none() {
                    failures.push(format!("[{loc}@{}] no {key}", viewport.0));
                }
            }
            for bad in horizontal_overflows(&rt, viewport.0) {
                failures.push(format!("[{loc}@{}] {bad}", viewport.0));
            }
        }
    }
    apply_locale("en");
    assert!(failures.is_empty(), "{failures:#?}");

    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::Updates;
    s.update.supported = true;
    s.update.status = updater::UpdateStatus::Downloading(found("9.9.9", None));
    s.update.progress = Some(scene_download_progress(None));
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(rt.find("update-progress-bar").is_some());
    assert!(
        rt.find("update-progress-fill").is_none(),
        "size unknown: an empty track, not a made-up fraction"
    );

    // Once the download is done the bar goes with the Downloading state.
    let rt = updates_rt(updater::UpdateStatus::Ready(found("9.9.9", None)), true);
    assert!(rt.find("update-progress").is_none());
}

/// Speed is smoothed, the estimate follows it, and sizes read naturally in
/// each locale's number format.
#[test]
fn download_speed_eta_and_sizes() {
    let pr = scene_download_progress(Some(43_200_000));
    let rate = pr.rate.unwrap();
    assert!(
        (rate - 2_598_870.0).abs() < 10_000.0,
        "steady 2.6 MB/s, got {rate}"
    );
    assert_eq!(pr.fraction(), Some(18_400_000.0 / 43_200_000.0));
    assert_eq!(pr.seconds_left(), Some(10), "24.8 MB left at 2.6 MB/s");
    assert_eq!(scene_download_progress(None).seconds_left(), None);

    let _locale = config::use_test_locale("en");
    use views::settings::format_size;
    assert_eq!(format_size(850_000), "850 KB");
    assert_eq!(format_size(1), "1 KB");
    assert_eq!(format_size(43_210_000), "43.2 MB");
    assert_eq!(format_size(1_500_000_000), "1.50 GB");
    apply_locale("de");
    assert_eq!(format_size(43_210_000), "43,2 MB");
    apply_locale("en");
}

#[test]
fn updates_page_in_a_build_without_updates_offers_no_actions() {
    let _locale = config::use_test_locale("en");
    let rt = updates_rt(updater::UpdateStatus::Idle, false);
    assert!(rt.find("check-updates").is_none());
    assert_eq!(
        views::settings::update_status_text(&rt.state),
        "Updates are turned off for this build."
    );
}

#[test]
fn update_switches_flip_and_persist() {
    let _locale = config::use_test_locale("en");
    // Serializes the process-global AUTO_CHECK/AUTO_INSTALL flags with the
    // other updater tests that flip them.
    let _g = config::use_test_config_dir();
    update::set_auto_check(true);
    update::set_auto_install(false);
    let mut rt = updates_rt(updater::UpdateStatus::Idle, true);
    assert!(
        rt.state.update.auto_check && !rt.state.update.auto_install,
        "defaults"
    );
    click(&mut rt, "auto-install-toggle");
    assert!(rt.state.update.auto_install);
    assert_eq!(config::load_update_prefs(), (true, true), "persisted");
    assert!(update::auto_install(), "the scheduler sees it");
    click(&mut rt, "auto-check-toggle");
    assert!(!rt.state.update.auto_check);
    assert_eq!(config::load_update_prefs(), (false, true));
    assert!(!update::auto_check());
    // Back to defaults (the flags are process-global).
    click(&mut rt, "auto-check-toggle");
    click(&mut rt, "auto-install-toggle");
    assert_eq!(config::load_update_prefs(), (true, false));
}

#[test]
fn switching_auto_install_off_drops_a_waiting_download() {
    let _locale = config::use_test_locale("en");
    let _g = config::use_test_config_dir();
    let mut s = settings_state(&[], &[]);
    s.update.auto_install = true;
    s.update.status = updater::UpdateStatus::Ready(found("9.9.9", None));
    updater::set_auto_install(&mut s, false);
    assert_eq!(
        s.update.status,
        updater::UpdateStatus::Available(found("9.9.9", None)),
        "no longer installs on quit, still offered"
    );
    updater::set_auto_install(&mut s, false);
    assert!(!s.update.auto_install);
}

#[test]
fn a_found_update_is_offered_without_clobbering_one_in_flight() {
    let _locale = config::use_test_locale("en");
    let mut s = settings_state(&[], &[]);
    updater::on_found(&mut s, found("9.9.9", Some("n")));
    assert_eq!(
        s.update.status,
        updater::UpdateStatus::Available(found("9.9.9", Some("n")))
    );
    assert!(s.update.last_checked.is_some());
    // The same version already downloading / ready stays as it is …
    s.update.status = updater::UpdateStatus::Ready(found("9.9.9", None));
    updater::on_found(&mut s, found("9.9.9", None));
    assert!(matches!(s.update.status, updater::UpdateStatus::Ready(_)));
    // … a newer one replaces it in the offer.
    updater::on_found(&mut s, found("9.9.10", None));
    assert_eq!(
        s.update.status,
        updater::UpdateStatus::Available(found("9.9.10", None))
    );
    // Restarting into an update is never interrupted.
    s.update.status = updater::UpdateStatus::Restarting("9.9.10".into());
    updater::on_found(&mut s, found("9.9.11", None));
    assert!(matches!(
        s.update.status,
        updater::UpdateStatus::Restarting(_)
    ));
}

#[test]
fn release_notes_render_as_headings_and_bullets() {
    let lines = views::settings::release_note_lines(
        "New\n• Settings → Updates page\n\nFixed\n- A crash\n* Another\n## Heading\nJust a sentence of prose that is long enough to not be a heading.",
    );
    assert_eq!(
        lines,
        vec![
            (true, "New".to_string()),
            (false, "• Settings → Updates page".to_string()),
            (true, "Fixed".to_string()),
            (false, "• A crash".to_string()),
            (false, "• Another".to_string()),
            (true, "Heading".to_string()),
            (
                false,
                "Just a sentence of prose that is long enough to not be a heading.".to_string()
            ),
        ]
    );
    // A one-line note (the old manifests: "Soul Audio Player v0.4.1") is plain text.
    assert_eq!(
        views::settings::release_note_lines("Soul Audio Player v0.4.1"),
        vec![(false, "Soul Audio Player v0.4.1".to_string())]
    );
}

/// Long release notes collapse to the first few lines with a Show more toggle that expands
/// the rest; short notes show in full with no toggle.
#[test]
fn release_notes_collapse_with_a_show_more_toggle() {
    let _locale = config::use_test_locale("en");
    // 8 note lines (a heading + seven bullets), past the 6-line cap, so the toggle appears.
    let notes = "New\n- One\n- Two\n- Three\n- Four\n- Five\n- Six\n- Seven";
    let mut rt = updates_rt(
        updater::UpdateStatus::Available(found("9.9.9", Some(notes))),
        true,
    );
    let texts = |rt: &Runtime<State>| -> Vec<String> {
        rt.elements()
            .into_iter()
            .filter(|e| !e.exiting)
            .filter_map(|e| e.text)
            .collect()
    };
    assert!(rt.find("update-notes").is_some(), "the notes panel shows");
    assert!(
        rt.find("update-notes-toggle").is_some(),
        "notes past the cap offer a Show more toggle"
    );
    assert!(
        texts(&rt).iter().any(|t| t == "• Five"),
        "the first cap lines show while collapsed"
    );
    assert!(
        !texts(&rt).iter().any(|t| t == "• Six"),
        "lines past the cap are hidden while collapsed"
    );
    click(&mut rt, "update-notes-toggle");
    assert!(
        rt.state.update_notes_expanded,
        "the toggle expands the notes"
    );
    assert!(
        texts(&rt).iter().any(|t| t == "• Six") && texts(&rt).iter().any(|t| t == "• Seven"),
        "every note shows once expanded"
    );
}

/// A short note (at or under the cap) shows in full with no toggle.
#[test]
fn short_release_notes_show_in_full_without_a_toggle() {
    let _locale = config::use_test_locale("en");
    let rt = updates_rt(
        updater::UpdateStatus::Available(found("9.9.9", Some("New\n- One\n- Two"))),
        true,
    );
    assert!(rt.find("update-notes").is_some());
    assert!(
        rt.find("update-notes-toggle").is_none(),
        "a short note needs no toggle"
    );
}

/// Pressing Check Now re-collapses the notes, so a newly found version starts collapsed
/// rather than inheriting the previous release's expanded state.
#[test]
fn checking_for_updates_recollapses_the_release_notes() {
    let _locale = config::use_test_locale("en");
    let notes = "New\n- One\n- Two\n- Three\n- Four\n- Five\n- Six\n- Seven";
    let mut rt = updates_rt(
        updater::UpdateStatus::Available(found("9.9.9", Some(notes))),
        true,
    );
    click(&mut rt, "update-notes-toggle");
    assert!(
        rt.state.update_notes_expanded,
        "expanded after the first press"
    );
    click(&mut rt, "check-updates");
    assert!(
        !rt.state.update_notes_expanded,
        "Check Now re-collapses the notes"
    );
}

#[test]
fn update_status_and_last_checked_read_naturally() {
    let _locale = config::use_test_locale("en");
    use std::time::Duration;
    let mut s = settings_state(&[], &[]);
    s.update.supported = true;
    let text = |s: &State| views::settings::update_status_text(s);
    assert_eq!(text(&s), "Not checked yet.");
    s.update.status = updater::UpdateStatus::UpToDate;
    assert_eq!(text(&s), "Soul Audio Player is up to date.");
    s.update.status = updater::UpdateStatus::Ready(found("1.2.3", None));
    assert_eq!(
        text(&s),
        "Version 1.2.3 is downloaded and installs when you quit Soul Audio Player."
    );
    s.update.status = updater::UpdateStatus::Failed(
        "Could not fetch a valid release JSON from the remote".into(),
    );
    assert_eq!(
        text(&s),
        "Couldn't reach the update server. Check your internet connection and try again.",
        "a network failure reads as one, not as the library's error"
    );
    s.update.status = updater::UpdateStatus::Failed("signature verification failed".into());
    assert_eq!(
        text(&s),
        "The downloaded update failed its signature check, so it was not installed."
    );
    let ago = views::settings::last_checked_text;
    assert_eq!(ago(Duration::from_secs(20)), "Last checked just now");
    assert_eq!(ago(Duration::from_secs(5 * 60)), "Last checked 5 min ago");
    assert_eq!(
        ago(Duration::from_secs(3 * 3600 + 10)),
        "Last checked 3 h ago"
    );
}

#[test]
fn settings_nav_lists_categories_and_defaults_to_appearance() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(settings_state(&[], &[]), view, (1100.0, 720.0), env);
    rt.frame(0.0);
    for key in ["cat-appearance", "cat-music-data", "cat-audio", "cat-about"] {
        assert!(rt.find(key).is_some(), "settings category rail has {key}");
    }
    // The default category is Appearance (theme + language cards); the Audio
    // category's ReplayGain card isn't rendered until it's selected.
    assert!(
        rt.find("appearance").is_some(),
        "default category shows the Appearance card"
    );
    assert!(
        rt.find("language").is_some(),
        "Appearance also hosts the Language card"
    );
    assert!(
        rt.find("sp-stage-replaygain").is_none(),
        "ReplayGain lives under the Audio category, not the default view"
    );
}

#[test]
fn clicking_settings_categories_switches_the_content() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(settings_state(&[], &[]), view, (1100.0, 720.0), env);
    rt.frame(0.0);
    // Default category is Appearance.
    assert!(rt.find("appearance").is_some());
    assert!(rt.find("sp-stage-replaygain").is_none());
    // Click Audio → the Output + ReplayGain cards appear, Appearance hides.
    click_key(&mut rt, "cat-audio");
    assert!(
        rt.find("sp-stage-output").is_some(),
        "Audio shows the Output card"
    );
    assert!(
        rt.find("sp-stage-replaygain").is_some(),
        "Audio shows the ReplayGain card"
    );
    assert!(
        rt.find("appearance").is_none(),
        "the Appearance card is hidden under Audio"
    );
    // Click Music Data → the sources card (keyed "sources").
    click_key(&mut rt, "cat-music-data");
    assert!(
        rt.find("sources").is_some(),
        "Music Data shows the sources card"
    );
    assert!(rt.find("sp-stage-replaygain").is_none());
    // Click Updates → the update status + automatic-updates cards.
    click_key(&mut rt, "cat-updates");
    assert!(
        rt.find("updates").is_some(),
        "Updates shows the status card"
    );
    assert!(rt.find("automatic-updates").is_some());
    assert!(rt.find("sources").is_none());
    // Click About → the version / support card (keyed "about").
    click_key(&mut rt, "cat-about");
    assert!(rt.find("about").is_some(), "About shows the version card");
    assert!(
        rt.find("updates").is_none(),
        "updates moved to their own page"
    );
    // Back to Appearance.
    click_key(&mut rt, "cat-appearance");
    assert!(rt.find("appearance").is_some(), "back to Appearance");
}

/// The Appearance theme grid lists System, the built-ins, and every custom
/// theme, and clicking a card selects it.
#[test]
fn theme_grid_lists_builtins_and_customs_and_selects() {
    let _guard = config::use_test_config_dir();
    let mut st = settings_state(&[], &[]);
    st.custom_themes
        .push(crate::theme::test_spec("ocean", "Ocean", true));
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(st, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(rt.find("theme-card-system").is_some(), "System card");
    assert!(rt.find("theme-card-day").is_some(), "Day card");
    assert!(rt.find("theme-card-night").is_some(), "Night card");
    assert!(rt.find("theme-card-ocean").is_some(), "custom card");
    click_key(&mut rt, "theme-card-ocean");
    assert_eq!(rt.state.active_theme, "ocean");
}

/// Pure import core: valid JSON is added and selected; invalid input is
/// rejected with errors and changes nothing.
#[test]
fn import_theme_json_adds_valid_and_rejects_invalid() {
    let _guard = config::use_test_config_dir();
    let mut s = settings_state(&[], &[]);

    let spec = crate::theme::test_spec("ocean", "Ocean", true);
    let r = import_theme_json(&mut s, &serde_json::to_string(&spec).unwrap());
    assert!(r.errors.is_empty());
    assert!(s.custom_themes.iter().any(|t| t.id == "ocean"));
    assert_eq!(s.active_theme, "ocean");

    let before = s.custom_themes.len();
    let r = import_theme_json(&mut s, "{ not json");
    assert!(!r.errors.is_empty());
    assert_eq!(s.custom_themes.len(), before, "nothing added on bad JSON");

    let reserved = crate::theme::test_spec("night", "X", true);
    let r = import_theme_json(&mut s, &serde_json::to_string(&reserved).unwrap());
    assert!(
        r.errors
            .iter()
            .any(|e| matches!(e, crate::theme::ThemeIssue::ReservedName))
    );
}

/// End-to-end: Import opens an open-file dialog; answering it with a valid
/// theme adds and selects it.
#[test]
fn importing_a_theme_file_through_the_button() {
    let _guard = config::use_test_config_dir();
    let spec = crate::theme::test_spec("ocean", "Ocean", true);
    let path = std::env::temp_dir().join(format!("soul-theme-in-{}.json", std::process::id()));
    std::fs::write(&path, serde_json::to_string_pretty(&spec).unwrap()).unwrap();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(settings_state(&[], &[]), view, (1100.0, 720.0), env);
    rt.frame(0.0);
    click_key(&mut rt, "theme-import");
    rt.frame(0.0);
    let (kind, _opts) = rt.file_dialog().expect("Import opens a file dialog");
    assert_eq!(kind, FileDialogKind::Open);
    rt.resolve_file_dialog(Some(path.clone())).unwrap();
    rt.frame(0.0);
    assert!(rt.state.custom_themes.iter().any(|t| t.id == "ocean"));
    assert_eq!(rt.state.active_theme, "ocean");
    let _ = std::fs::remove_file(&path);
}

/// End-to-end: Export opens a save dialog; answering it writes the theme JSON.
#[test]
fn exporting_a_custom_theme_through_the_button() {
    let _guard = config::use_test_config_dir();
    let mut st = settings_state(&[], &[]);
    st.custom_themes
        .push(crate::theme::test_spec("ocean", "Ocean", true));
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(st, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    click_key(&mut rt, "theme-export-ocean");
    rt.frame(0.0);
    let (kind, _opts) = rt.file_dialog().expect("Export opens a save dialog");
    assert_eq!(kind, FileDialogKind::Save);
    let out = std::env::temp_dir().join(format!("soul-theme-out-{}.json", std::process::id()));
    rt.resolve_file_dialog(Some(out.clone())).unwrap();
    rt.frame(0.0);
    let txt = std::fs::read_to_string(&out).expect("export wrote the file");
    assert!(txt.contains("\"id\": \"ocean\""), "wrote the theme: {txt}");
    let _ = std::fs::remove_file(&out);
}

/// Delete asks for confirmation first, then removes the theme and its file,
/// falling back to the system theme when the deleted one was active.
#[test]
fn deleting_a_custom_theme_confirms_then_removes() {
    let _guard = config::use_test_config_dir();
    let spec = crate::theme::test_spec("ocean", "Ocean", true);
    config::save_custom_theme(&spec).unwrap();
    let mut st = settings_state(&[], &[]);
    st.custom_themes.push(spec);
    st.active_theme = "ocean".to_string();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(st, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    // Clicking Delete arms the in-card confirmation (Confirm/Cancel appear).
    click_key(&mut rt, "theme-delete-ocean");
    rt.frame(0.0);
    assert_eq!(rt.state.theme_delete_confirm.as_deref(), Some("ocean"));
    assert!(
        rt.find("theme-delete-confirm-ocean").is_some(),
        "confirm chip shows"
    );
    assert!(
        rt.find("theme-delete-cancel-ocean").is_some(),
        "cancel chip shows"
    );
    // Confirming (the chip's action) deletes the theme, removes its file, and
    // falls back to the system theme. The action is exercised directly: the
    // Confirm/Cancel chips are adjacent and small, which `click_key` cannot
    // target reliably (see the keyboard-shortcuts note).
    delete_custom_theme(&mut rt.state, "ocean");
    assert!(rt.state.custom_themes.is_empty(), "removed from state");
    assert_eq!(rt.state.active_theme, "system", "fell back to system");
    assert!(config::load_custom_themes().is_empty(), "file removed");
}

/// The editor: open New, edit a token, Save. The theme is added, persisted,
/// and selected, and the editor closes.
#[test]
fn theme_editor_new_edit_and_save() {
    let _guard = config::use_test_config_dir();
    let mut s = settings_state(&[], &[]);
    open_theme_editor_new(&mut s, true);
    assert!(s.theme_editor.is_some(), "editor open");
    s.theme_name_buf = rune::TextEdit::new("My Theme");
    // Edit bg (token 0).
    theme_edit_token_start(&mut s, 0);
    s.theme_edit_buf = rune::TextEdit::new("#102030");
    commit_theme_token(&mut s);
    assert_eq!(s.theme_editor.as_ref().unwrap().draft.colors.bg, "#102030");
    save_theme_editor(&mut s);
    assert!(s.theme_editor.is_none(), "closed on save");
    let saved = s
        .custom_themes
        .iter()
        .find(|t| t.name == "My Theme")
        .expect("theme saved");
    assert_eq!(saved.colors.bg, "#102030");
    assert_eq!(s.active_theme, saved.id, "the new theme is selected");
    assert!(
        !config::load_custom_themes().is_empty(),
        "persisted to disk"
    );
}

/// Save is refused while a critical contrast pair fails; the editor stays
/// open and the error is surfaced.
#[test]
fn theme_editor_save_blocks_on_failing_contrast() {
    let _guard = config::use_test_config_dir();
    let mut s = settings_state(&[], &[]);
    open_theme_editor_new(&mut s, true);
    s.theme_name_buf = rune::TextEdit::new("Bad");
    theme_edit_token_start(&mut s, 0); // bg
    s.theme_edit_buf = rune::TextEdit::new("#111111");
    commit_theme_token(&mut s);
    theme_edit_token_start(&mut s, 1); // fg, nearly equal to bg
    s.theme_edit_buf = rune::TextEdit::new("#131313");
    commit_theme_token(&mut s);
    save_theme_editor(&mut s);
    assert!(s.theme_editor.is_some(), "stays open on bad contrast");
    assert!(s.theme_feedback.as_ref().unwrap().errors.iter().any(|e| {
        matches!(
            e,
            crate::theme::ThemeIssue::Contrast {
                pair: 0,
                critical: true,
                ..
            }
        )
    }));
}

/// The colour picker: opening a token seeds the working HSV, the hue/sat/val
/// setters write a valid hex onto the draft, and the hue survives a greyscale
/// value (where hue is otherwise undefined).
#[test]
fn color_picker_sliders_update_the_token() {
    let _guard = config::use_test_config_dir();
    let mut s = settings_state(&[], &[]);
    open_theme_editor_new(&mut s, true);
    theme_edit_token_start(&mut s, 3); // primary
    assert!(s.theme_edit_hsv.is_some(), "picker seeds a working HSV");

    // Set a pure red via the sliders.
    theme_picker_set_hue(&mut s, 0.0);
    theme_picker_set_sv(&mut s, 1.0, 1.0);
    assert_eq!(
        s.theme_editor.as_ref().unwrap().draft.colors.primary,
        "#ff0000",
        "sliders write hex onto the draft"
    );
    // The hex buffer mirrors the sliders so the field tracks them.
    assert_eq!(s.theme_edit_buf.text, "#ff0000");

    // Drop the value to black, then raise it: the hue (red) is preserved.
    theme_picker_set_sv(&mut s, 1.0, 0.0);
    assert_eq!(s.theme_edit_hsv.unwrap()[0], 0.0, "hue kept at black");
    theme_picker_set_sv(&mut s, 1.0, 1.0);
    assert_eq!(
        s.theme_editor.as_ref().unwrap().draft.colors.primary,
        "#ff0000",
        "back to red, not reset to another hue"
    );

    // Typing a hex re-seeds the working HSV so the sliders follow it.
    s.theme_edit_buf = rune::TextEdit::new("#00ff00");
    theme_commit_hex(&mut s);
    let [h, _, _] = s.theme_edit_hsv.unwrap();
    assert!((h - 120.0).abs() < 1.0, "typed green re-seeds hue ~120");
}

/// Edit opens the editor on the existing theme and keeps its id on save.
#[test]
fn theme_editor_edit_keeps_the_id() {
    let _guard = config::use_test_config_dir();
    let mut s = settings_state(&[], &[]);
    s.custom_themes
        .push(crate::theme::test_spec("ocean", "Ocean", true));
    open_theme_editor_edit(&mut s, "ocean");
    let ed = s.theme_editor.as_ref().expect("editor open");
    assert_eq!(ed.editing_existing.as_deref(), Some("ocean"));
    assert_eq!(s.theme_name_buf.text, "Ocean");
    save_theme_editor(&mut s);
    assert_eq!(
        s.custom_themes.iter().filter(|t| t.id == "ocean").count(),
        1,
        "no duplicate on edit-save"
    );
}

/// A new theme whose name matches an existing custom theme is a duplicate:
/// detected, and the save is refused (the editor stays open).
#[test]
fn theme_editor_blocks_a_duplicate_name() {
    let _guard = config::use_test_config_dir();
    let mut s = settings_state(&[], &[]);
    s.custom_themes
        .push(crate::theme::test_spec("ocean", "Ocean", true));
    open_theme_editor_new(&mut s, true);
    s.theme_name_buf = rune::TextEdit::new("Ocean"); // slug "ocean" already taken
    let draft = theme_editor_draft(&s).unwrap();
    assert!(theme_name_collides(&s, &draft), "duplicate name detected");
    save_theme_editor(&mut s);
    assert_eq!(
        s.custom_themes.iter().filter(|t| t.id == "ocean").count(),
        1,
        "the duplicate was not saved"
    );
    assert!(s.theme_editor.is_some(), "editor stays open on duplicate");
}

/// The Spruce built-in is selectable and resolves to its palette.
#[test]
fn spruce_builtin_is_selectable() {
    let mut s = settings_state(&[], &[]);
    set_active_theme(&mut s, "spruce".to_string());
    assert_eq!(s.active_theme, "spruce");
    let p = current_palette(&s, false);
    assert_eq!(p.bg, crate::theme::resolve_palette("spruce", &[], false).bg);
}

/// Editing a built-in forks it into a NEW custom seeded from its colours
/// (built-ins cannot be changed in place), which then saves as a custom.
#[test]
fn editing_a_builtin_forks_it_to_a_new_custom() {
    // The fork's name is localized (`open_theme_editor_fork` -> `settings.themeCopyName`),
    // so pin the locale: without the lock a concurrent locale-sweep test flips the global
    // locale mid-test, shifting the generated name so `save_theme_editor` rejects it as a
    // collision and the fork is never saved (the parallel-only flake). Locale lock first,
    // then the config dir, matching the lock order used elsewhere.
    let _locale = config::use_test_locale("en");
    let _guard = config::use_test_config_dir();
    let mut s = settings_state(&[], &[]);
    open_theme_editor_fork(&mut s, "spruce", false);
    let ed = s.theme_editor.as_ref().expect("editor open");
    assert!(ed.editing_existing.is_none(), "a fork is a new theme");
    let spruce_bg = crate::theme::resolve_spec("spruce", &[], false).colors.bg;
    assert_eq!(ed.draft.colors.bg, spruce_bg, "seeded from Spruce");
    assert!(!s.theme_name_buf.text.is_empty(), "has a copy name");
    save_theme_editor(&mut s);
    assert!(
        s.custom_themes.iter().any(|t| t.colors.bg == spruce_bg),
        "the fork saved as a custom theme"
    );
}

/// A built-in theme card offers Duplicate + Export (it can't be edited in
/// place); a custom offers Edit + Export + Delete; System (a meta-selection)
/// offers none.
#[test]
fn builtin_cards_offer_duplicate_custom_offers_edit() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut st = settings_state(&[], &[]);
    st.custom_themes
        .push(crate::theme::test_spec("ocean", "Ocean", true));
    let mut rt = Runtime::new(st, view, (1100.0, 900.0), env);
    rt.frame(0.0);
    // Built-ins: Duplicate, not Edit (Edit never silently makes a copy).
    assert!(
        rt.find("theme-duplicate-day").is_some(),
        "Day has Duplicate"
    );
    assert!(
        rt.find("theme-edit-day").is_none(),
        "Day has no in-place Edit"
    );
    assert!(rt.find("theme-export-night").is_some(), "Night has Export");
    assert!(
        rt.find("theme-duplicate-spruce").is_some(),
        "Spruce has Duplicate"
    );
    // Custom: edits in place, no Duplicate action.
    assert!(rt.find("theme-edit-ocean").is_some(), "custom has Edit");
    assert!(
        rt.find("theme-duplicate-ocean").is_none(),
        "custom is not Duplicated"
    );
    assert!(rt.find("theme-delete-ocean").is_some(), "custom has Delete");
    assert!(
        rt.find("theme-duplicate-system").is_none(),
        "System has no Duplicate"
    );
    assert!(
        rt.find("theme-delete-day").is_none(),
        "a built-in has no Delete"
    );
}

/// End-to-end: the New theme button opens the editor modal with its controls.
#[test]
fn new_theme_button_opens_the_editor() {
    let _guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(settings_state(&[], &[]), view, (1100.0, 1400.0), env);
    rt.frame(0.0);
    click_key(&mut rt, "theme-new");
    rt.frame(0.0);
    assert!(rt.state.theme_editor.is_some(), "editor opened");
    assert!(rt.find("theme-editor").is_some(), "modal renders");
    assert!(rt.find("theme-editor-name").is_some(), "name field");
    assert!(rt.find("theme-editor-color-bg").is_some(), "bg token row");
    assert!(rt.find("theme-editor-save").is_some(), "save button");
}

#[test]
fn settings_controls_apply_their_effect_on_click() {
    // These clicks persist (theme/ReplayGain `save_*`), isolate config to a
    // temp dir so the test never clobbers the user's real settings.
    let _config_guard = config::use_test_config_dir();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    // Appearance (the default tab): clicking a theme updates the selection.
    let mut rt = Runtime::new(settings_state(&[], &[]), view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert_eq!(rt.state.settings_tab, SettingsTab::Appearance);
    click_key(&mut rt, "theme-card-night");
    assert_eq!(rt.state.active_theme, "night");
    click_key(&mut rt, "theme-card-day");
    assert_eq!(rt.state.active_theme, "day");
    // Assert only the click-driven transition, like the theme buttons above.
    click_key(&mut rt, "album-year-release");
    assert_eq!(rt.state.album_year, config::AlbumYearSource::Release);
    click_key(&mut rt, "album-year-original");
    assert_eq!(rt.state.album_year, config::AlbumYearSource::Original);

    // Audio controls: start on the Audio tab so the ReplayGain toggle is laid out,
    // then clicking it flips normalization on (Auto) and back off.
    let mut s = settings_state(&[], &[]);
    s.settings_tab = SettingsTab::Audio;
    s.replaygain_mode = ReplayGainMode::Off;
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    click_key(&mut rt, "rg-toggle");
    assert_eq!(
        rt.state.replaygain_mode,
        ReplayGainMode::Auto,
        "toggles on to Auto"
    );
    click_key(&mut rt, "rg-toggle");
    assert_eq!(
        rt.state.replaygain_mode,
        ReplayGainMode::Off,
        "toggles back off"
    );
}

#[test]
fn library_sort_toggle_reveals_the_sort_bar() {
    let host = PlayerHandle::offline();
    host.open_folder(&testdata_dir()).expect("scan testdata");
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(State::new(host), view, (1100.0, 720.0), env);
    rt.frame(0.0);
    // The sort pills sit behind the top bar's Sort toggle now, so the Tracks
    // page opens clean rather than showing a pill bar by default.
    assert!(
        rt.find("tracks-sort-toggle").is_some(),
        "the Sort toggle is in the Tracks top bar"
    );
    assert!(
        rt.find("sort-bar").is_none(),
        "the sort bar is hidden until Sort is clicked"
    );
    click_key(&mut rt, "tracks-sort-toggle");
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        rt.find("sort-bar").is_some(),
        "clicking Sort reveals the sort bar"
    );
    for key in ["sort-artist", "sort-album", "sort-title", "sort-folder"] {
        assert!(rt.find(key).is_some(), "sort option {key} present");
    }
}

/// The sort bar also offers the two client-side loudness pills (DR, Loudness): they
/// render, clicking one records the loudness sort, and clicking a baked-axis pill
/// clears it again (the two are mutually exclusive).
#[test]
fn sort_bar_loudness_pills_set_and_clear_the_loudness_sort() {
    let host = PlayerHandle::offline();
    host.open_folder(&testdata_dir()).expect("scan testdata");
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(State::new(host), view, (1100.0, 720.0), env);
    rt.frame(0.0);
    // Reveal the sort bar (it's behind the Sort toggle) before its pills.
    click_key(&mut rt, "tracks-sort-toggle");
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert!(rt.find("sort-dr").is_some(), "the DR sort pill renders");
    assert!(
        rt.find("sort-loudness").is_some(),
        "the Loudness sort pill renders"
    );

    click_key(&mut rt, "sort-dr");
    assert_eq!(
        rt.state.loudness_sort,
        Some(LoudnessKey::Dr),
        "clicking DR records the loudness sort"
    );

    click_key(&mut rt, "sort-title");
    assert_eq!(
        rt.state.loudness_sort, None,
        "clicking a baked-axis pill clears the loudness sort"
    );
}

/// The loudness columns, end to end through the real `view`: on a wide pane DR (the
/// headline) and Integrated LUFS (secondary) both render; on a phone-width (compact)
/// pane BOTH drop so the folded title/artist keep their room. This guards the overflow
/// regression that first appeared when both columns were added to every row, and the
/// 320px title-crush that appeared when DR alone stayed on a compact pane. (The Standard
/// tier, where DR shows but LUFS does not, is pinned precisely in
/// `library::tracks_header_row_shows_the_labels_its_tier_reveals`.)
#[test]
fn dr_and_lufs_show_on_a_wide_pane_and_both_drop_on_a_compact_one() {
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let populated = || {
        let host = PlayerHandle::offline();
        host.open_folder(&testdata_dir()).expect("scan testdata");
        State::new(host)
    };
    let s = populated();
    let tid = s.library.first().map(|t| t.id).expect("a scanned track");

    // Wide window: the second frame reads the first's committed pane width, so the
    // wide tier is in play and the DR + LUFS cells both render for the first row.
    let mut wide = Runtime::new(s, view, (1400.0, 720.0), env);
    wide.frame(0.0);
    wide.frame(0.0);
    assert!(
        wide.find(&format!("dr-{tid}")).is_some(),
        "the DR column shows on a wide pane"
    );
    assert!(
        wide.find(&format!("lufs-{tid}")).is_some(),
        "the LUFS column shows on a wide pane"
    );

    // Narrow but still a desktop window (>= the 640 mobile breakpoint, so the library
    // renders rather than the mobile menu): the ~440pt pane is the compact tier, where
    // the whole loudness pair drops so the folded title/artist keep their room. A fresh
    // scan, so read its own first id (scan-assigned ids need not match the wide state's).
    let narrow_state = populated();
    let narrow_tid = narrow_state
        .library
        .first()
        .map(|t| t.id)
        .expect("a scanned track");
    let mut narrow = Runtime::new(narrow_state, view, (760.0, 720.0), env);
    narrow.frame(0.0);
    narrow.frame(0.0);
    assert!(
        narrow.find(&format!("dr-{narrow_tid}")).is_none(),
        "the DR column drops on a compact pane so the title keeps its room"
    );
    assert!(
        narrow.find(&format!("lufs-{narrow_tid}")).is_none(),
        "the LUFS column is hidden on a compact pane"
    );
}

/// The library refreshes itself when background loudness analysis completes: a
/// `TrackLoudnessAnalyzed` event flags a pending refresh, and the next `Tick`
/// consumes it (re-projecting the library so the new readouts appear) and clears
/// the flag. This keeps a full-library sweep down to at most one re-project per
/// tick instead of per analyzed track.
#[test]
fn loudness_analysis_refreshes_the_library_on_the_next_tick() {
    let host = PlayerHandle::offline();
    host.open_folder(&testdata_dir()).expect("scan testdata");
    let mut s = State::new(host);
    assert!(
        !s.loudness_dirty,
        "a fresh state has no pending loudness refresh"
    );

    s.apply(&Event::TrackLoudnessAnalyzed {
        path: std::path::PathBuf::from("somewhere/track.flac"),
        loudness: TrackLoudness {
            integrated_lufs: -14.0,
            lra: 6.0,
            true_peak_dbtp: -1.0,
            plr: 9.0,
            dr: 12.0,
        },
        audio_key: 0x8000_0000_0000_0001,
    });
    assert!(
        s.loudness_dirty,
        "a completed analysis flags the library for a refresh"
    );

    s.apply(&Event::Tick(soul_player_host::Tick {
        now_playing_id: None,
        position_secs: 0.0,
        duration_secs: None,
        state: PlayState::Stopped,
        shuffle: false,
        repeat: RepeatMode::Off,
        volume: 1.0,
        muted: false,
        analysis_pending: 0,
    }));
    assert!(!s.loudness_dirty, "the next tick consumes the refresh flag");
}

/// The grouping / `library_arc` caches are keyed solely by [`library_fingerprint`],
/// so the fingerprint MUST move when a track's loudness lands. The sweep's refetch
/// (`loudness_dirty` tick) replaces the library with same-id, same-order tracks that
/// now carry loudness; if the fingerprint ignored it, `grouped_albums()` (album DR
/// badges) and `library_arc()` (Tracks DR/LUFS cells) would keep serving the stale,
/// pre-analysis (blank) values until an unrelated structural change.
#[test]
fn library_fingerprint_moves_when_loudness_lands() {
    let host = PlayerHandle::offline();
    host.open_folder(&testdata_dir()).expect("scan testdata");
    let mut s = State::new(host);
    assert!(!s.library.is_empty(), "the test library has tracks");
    // A clean None -> Some transition (mirrors the sweep landing a first value).
    for t in &mut s.library {
        t.loudness = None;
    }
    let before = s.library_fingerprint();
    s.library[0].loudness = Some(TrackLoudness {
        integrated_lufs: -14.0,
        lra: 6.0,
        true_peak_dbtp: -1.0,
        plr: 9.0,
        dr: 12.0,
    });
    assert_ne!(
        before,
        s.library_fingerprint(),
        "a landed loudness value must move the fingerprint so the memoized caches refresh"
    );
}

#[test]
fn library_fingerprint_moves_when_album_keys_regroup() {
    let host = PlayerHandle::offline();
    host.open_folder(&testdata_dir()).expect("scan testdata");
    let mut s = State::new(host);
    assert!(!s.library.is_empty(), "the test library has tracks");
    let before = s.library_fingerprint();
    // A rescan re-groups the same ids, in the same order, under new albums.
    s.library[0].album_key = s.library[0].album_key.wrapping_add(1);
    assert_ne!(
        before,
        s.library_fingerprint(),
        "a re-grouped album must move the fingerprint so the album grouping refreshes"
    );
}

#[test]
fn scan_model_is_none_for_an_album_with_no_image_sides() {
    let host = PlayerHandle::offline();
    let root = e2e_lib_dir("scans_none");
    test_fixtures::put(
        &root,
        "Album/01.flac",
        &test_fixtures::flac_with_comments(&["ALBUM=A", "ARTIST=B", "TITLE=T", "TRACKNUMBER=1"]),
    );
    host.set_sources(&[(root, true)]).expect("scan");
    let s = State::new(host);
    let album = s
        .library
        .iter()
        .find_map(|t| t.album_ref)
        .expect("the staged album has a durable ref");
    assert!(
        s.scan_model(&album).is_none(),
        "an album with no image side files yields no scan model"
    );
}

#[test]
fn scan_model_is_memoized_while_stable_but_refreshes_when_the_side_file_set_changes() {
    let host = PlayerHandle::offline();
    let root = e2e_lib_dir("scans_staleness");
    // Embedded cover art, so `front.jpg` is a genuine scan, not the dropped cover.
    test_fixtures::put(
        &root,
        "Album/01.flac",
        &test_fixtures::flac_with_comments_and_art(&[
            "ALBUM=A",
            "ARTIST=B",
            "TITLE=T",
            "TRACKNUMBER=1",
        ]),
    );
    test_fixtures::put(&root, "Album/front.jpg", b"jpeg");
    host.set_sources(&[(root.clone(), true)]).expect("scan");
    let s = State::new(host);
    let album = s
        .library
        .iter()
        .find_map(|t| t.album_ref)
        .expect("the staged album has a durable ref");

    // A stable side set is memoized: the second call hands back the same `Rc`.
    let m1 = s.scan_model(&album).expect("the album has an image scan");
    let m2 = s.scan_model(&album).expect("still some on the second call");
    assert!(
        std::rc::Rc::ptr_eq(&m1, &m2),
        "a stable side set reuses the memoized model"
    );
    assert_eq!(m1.items.len(), 1);

    // A side-file-only change (a new booklet scan) with the SAME tracks must refresh
    // the model. `library_fingerprint` does not move for this, so a fingerprint-keyed
    // memo would keep serving the stale one-image model.
    test_fixtures::put(&root, "Album/booklet.jpg", b"jpeg-2");
    s.host
        .set_sources(&[(root.clone(), true)])
        .expect("rescan picks up the added side file");
    let m3 = s
        .scan_model(&album)
        .expect("the album still has image scans");
    assert_eq!(
        m3.items.len(),
        2,
        "the newly added scan appears in the refreshed model"
    );

    // Removing every image refreshes it the other way (the caller hides the section).
    std::fs::remove_file(root.join("Album").join("front.jpg")).unwrap();
    std::fs::remove_file(root.join("Album").join("booklet.jpg")).unwrap();
    s.host
        .set_sources(&[(root, true)])
        .expect("rescan picks up the removals");
    assert!(
        s.scan_model(&album).is_none(),
        "an album whose images were all removed yields no scan model"
    );
}

/// The ASYNC scan model (the album-detail Scans gallery's off-thread path) re-validates its
/// side set off the UI thread on each VISIT (the F-P1 staleness fix): after a side-file-only
/// change (tracks, and so `library_fingerprint`, unchanged), a REVISIT rebuilds the model
/// instead of serving the stale cached one. The sync `scan_model` guards this for its own
/// path; this pins the async `scan_model_ready` path the album-detail VIEW actually uses.
#[test]
fn async_scan_model_rebuilds_on_a_side_set_change_across_a_revisit() {
    let host = PlayerHandle::offline();
    let root = e2e_lib_dir("async_scans_staleness");
    // Embedded cover art, so `front.jpg` is a genuine scan (not the dropped header cover).
    test_fixtures::put(
        &root,
        "Album/01.flac",
        &test_fixtures::flac_with_comments_and_art(&[
            "ALBUM=A",
            "ARTIST=B",
            "TITLE=T",
            "TRACKNUMBER=1",
        ]),
    );
    test_fixtures::put(&root, "Album/front.jpg", b"jpeg");
    host.set_sources(&[(root.clone(), true)]).expect("scan");

    let mut s = State::new(host);
    s.warmer.wire(); // the async (off-thread) scan path, as the running app uses
    let album = s
        .library
        .iter()
        .find_map(|t| t.album_ref)
        .expect("the staged album has a durable ref");

    let ready_model = |sr: ScanReady| -> Option<std::rc::Rc<crate::scans::ScanModel>> {
        match sr {
            ScanReady::Ready(m) => m,
            ScanReady::Pending => panic!("expected a Ready scan model, got Pending"),
        }
    };

    // First visit: the model builds off the UI thread (Pending until it lands).
    assert!(
        matches!(s.scan_model_ready(&album), ScanReady::Pending),
        "a cold first visit is Pending while the model builds off-thread"
    );
    s.settle_warm();
    let m1 = ready_model(s.scan_model_ready(&album)).expect("one image scan (front.jpg)");
    assert_eq!(
        m1.items.len(),
        1,
        "front.jpg is the only scan on the first visit"
    );

    // A side-file-only change (add a booklet scan) with the SAME tracks: the library
    // fingerprint must NOT move, so a fingerprint-keyed async cache would serve stale.
    let fp_before = s.library_fingerprint();
    test_fixtures::put(&root, "Album/booklet.jpg", b"jpeg-2");
    s.host
        .set_sources(&[(root, true)])
        .expect("rescan picks up the added side file");
    assert_eq!(
        s.library_fingerprint(),
        fp_before,
        "a side-file-only change does not move the track-only library fingerprint"
    );

    // Same visit (not re-validated yet): the cached model is still served, unchanged.
    assert_eq!(
        ready_model(s.scan_model_ready(&album)).map(|m| m.items.len()),
        Some(1),
        "within one visit the cached model is served (staleness is bounded to the visit)"
    );
    s.settle_warm();

    // A REVISIT (a navigation clears `scan_revalidated`): the side set is re-validated off
    // the UI thread and the model is rebuilt to include the newly added scan.
    s.scan_revalidated.set(false);
    let _ = s.scan_model_ready(&album); // serves stale + schedules the off-thread re-validate
    s.settle_warm();
    let m2 = ready_model(s.scan_model_ready(&album)).expect("the album still has image scans");
    assert_eq!(
        m2.items.len(),
        2,
        "the revisit rebuilt the model with the added scan (not the stale one-image model)"
    );
}

/// The album-detail Scans section streams in off the UI thread (F-P1): with the warmer wired
/// and the album grouping already warm, the first frame that reaches the section shows the
/// `scans-pending` placeholder and NO grid; once the scan model lands it flips to the real
/// `scans-section`. Asserts the skeleton-vs-real distinction and the real scan count.
#[test]
fn album_detail_scans_section_goes_pending_then_ready_off_thread() {
    use rune::{Env, Runtime};
    let _locale = crate::config::use_test_locale("en");

    let host = PlayerHandle::offline();
    let root = e2e_lib_dir("scans_pending_ready");
    test_fixtures::put(
        &root,
        "Album/01.flac",
        &test_fixtures::flac_with_comments_and_art(&[
            "ALBUM=A",
            "ARTIST=B",
            "TITLE=T",
            "TRACKNUMBER=1",
        ]),
    );
    test_fixtures::put(&root, "Album/front.jpg", b"jpeg");
    test_fixtures::put(&root, "Album/booklet.jpg", b"jpeg-2");
    host.set_sources(&[(root, true)]).expect("scan");

    let mut s = State::new(host);
    let album = s
        .library
        .iter()
        .find_map(|t| t.album_ref)
        .expect("the staged album has a durable ref");
    s.media.wire(std::sync::Arc::new(|| {}));
    s.warmer.wire();
    s.open_album = Some(AlbumRef {
        key: 0,
        name: "A".into(),
        album: Some(album),
    });
    s.route = Route::Album;

    // Placeholder on the first build (asserted at the STATE level so it is DETERMINISTIC):
    // the async accessor reports `Pending` on the first visit, which the album-detail view
    // renders as the `scans-pending` placeholder. (An offline scan build is near-instant, so
    // a RENDERED Pending frame is racy: the worker's repaint poke lands the model within the
    // same `rt.frame`. The state accessor pins the Pending branch without that race.)
    assert!(
        matches!(s.scan_model_ready(&album), ScanReady::Pending),
        "the Scans section is Pending (placeholder) on the first visit, before the model builds"
    );
    s.settle_warm();
    match s.scan_model_ready(&album) {
        ScanReady::Ready(Some(m)) => assert_eq!(
            m.items.len(),
            2,
            "both scans (front + booklet) resolve once the off-thread model settles"
        ),
        _ => panic!("expected a Ready scan model after the off-thread build settles"),
    }

    // Through the real album-detail VIEW: once the grouping warms, the real `scans-section`
    // renders (the model is cached from above), never the pending placeholder. Ignore
    // `exiting` elements (a replaced key lingers through its exit transition).
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 1600.0), env);
    let has = |rt: &Runtime<State>, key: &str| {
        rt.elements()
            .iter()
            .any(|e| !e.exiting && e.key.as_deref() == Some(key))
    };
    rt.frame(0.0); // page-level skeleton while the album grouping builds off-thread
    rt.update(|s: &mut State, _tx: &mut Tx| s.settle_warm());
    rt.frame(0.0); // grouping warm -> real page; second frame reads back the pane width
    rt.frame(0.0);
    assert!(
        has(&rt, "scans-section"),
        "the real Scans grid renders in the album-detail view once the model is warm"
    );
    assert!(
        !has(&rt, "scans-pending"),
        "no pending placeholder once the real grid paints"
    );
}

/// Encode a tiny solid-colour raster to in-memory bytes with real headers, so the
/// indexer reads a format + dims and the media cache decodes a real texture.
#[cfg(test)]
fn scan_fixture_raster(w: u32, h: u32, rgb: [u8; 3], fmt: image::ImageFormat) -> Vec<u8> {
    let img = image::RgbImage::from_pixel(w, h, image::Rgb(rgb));
    let mut buf = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut buf, fmt)
        .expect("encode the fixture image");
    buf.into_inner()
}

/// The album Scans grid renders one cell per image scan, in the model's role order,
/// under a counted header, with the thumbs decoded (headless, via `Image::wait`).
#[test]
fn scans_grid_renders_role_ordered_cells_and_a_counted_header() {
    use rune::{Env, Runtime};
    use soul_player_host::SideRole;
    let _locale = crate::config::use_test_locale("en");

    let host = PlayerHandle::offline();
    let root = e2e_lib_dir("scans_grid");
    // Embedded cover art, so every external side image below is a genuine scan.
    test_fixtures::put(
        &root,
        "Album/01.flac",
        &test_fixtures::flac_with_comments_and_art(&[
            "ALBUM=A",
            "ARTIST=B",
            "TITLE=T",
            "TRACKNUMBER=1",
        ]),
    );
    // A multi-format, multi-role side set: Front, Obi (JXL), two Booklets, Back. Each raster
    // has DISTINCT dimensions so the content-dedup (keyed on `(size, dims)` for a local scan
    // with no content hash) keeps all five: same-size solid-color JPEGs/PNGs encode to the
    // same byte length regardless of color, so equal-dimension fixtures would collapse to one.
    test_fixtures::put(
        &root,
        "Album/front.jpg",
        &scan_fixture_raster(60, 60, [200, 60, 60], image::ImageFormat::Jpeg),
    );
    test_fixtures::put(
        &root,
        "Album/back.jpg",
        &scan_fixture_raster(62, 62, [60, 60, 200], image::ImageFormat::Jpeg),
    );
    test_fixtures::put(
        &root,
        "Album/booklet (1).png",
        &scan_fixture_raster(40, 56, [60, 200, 60], image::ImageFormat::Png),
    );
    test_fixtures::put(
        &root,
        "Album/booklet (2).png",
        &scan_fixture_raster(42, 58, [60, 200, 120], image::ImageFormat::Png),
    );
    test_fixtures::put(
        &root,
        "Album/obi.jxl",
        include_bytes!("perf/testdata/tiny.jxl"),
    );
    host.set_sources(&[(root, true)]).expect("scan");

    let mut s = State::new(host);
    let album = s
        .library
        .iter()
        .find_map(|t| t.album_ref)
        .expect("the staged album has a durable ref");

    // The pure model: five image scans in role-rank order (Front < Obi < Booklet < Back),
    // booklets natural-sorted (1 before 2).
    let model = s.scan_model(&album).expect("the album has image scans");
    assert_eq!(model.items.len(), 5, "every image side is a scan");
    assert_eq!(
        model.items.iter().map(|i| i.role).collect::<Vec<_>>(),
        vec![
            SideRole::Front,
            SideRole::Obi,
            SideRole::Booklet,
            SideRole::Booklet,
            SideRole::Back,
        ],
        "cells order by role rank, then natural name (booklet 1 < 2)"
    );

    // Pre-warm the thumbs through the media pool: schedule each, `settle` until the pool lands
    // them, then re-request (a mem hit) and block on `Image::wait()` so the render sees real
    // textures (the media cache replaces scan_art's former inline decode).
    s.media.wire(std::sync::Arc::new(|| {}));
    s.media.rebind_library(&s.host);
    let want = media::DisplaySize {
        px: 176.0,
        scale: 2.0,
    };
    for it in &model.items {
        let _ = s.media.scan_image(it, album, want);
    }
    s.media.settle();
    for it in &model.items {
        if let Some(img) = s.media.scan_image(it, album, want).full {
            let _ = img.wait();
            assert!(
                img.error().is_none(),
                "the {:?} scan thumb decoded without error",
                it.role
            );
        }
    }

    s.open_album = Some(AlbumRef {
        key: 0,
        name: "A".into(),
        album: Some(album),
    });
    s.route = Route::Album;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    // A tall window so the whole detail page (one track + the grid) lays out unclipped.
    let mut rt = Runtime::new(s, view, (1100.0, 1600.0), env);
    rt.set_live_waker(std::sync::Arc::new(|| {}));
    rt.frame(0.0);
    rt.frame(0.0); // the second frame reads back the measured content-pane width

    assert!(
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("scans-section")),
        "the Scans section renders for an album with scans"
    );
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.text.as_deref() == Some("5 scans")),
        "the counted header reads '5 scans'"
    );

    // Cells in visual order (top-to-bottom, then left-to-right) follow the model order.
    let by_index: std::collections::HashMap<u32, SideRole> =
        model.items.iter().map(|i| (i.index, i.role)).collect();
    let mut cells: Vec<([f32; 4], u32)> = rt
        .elements()
        .iter()
        .filter_map(|e| {
            let idx: u32 = e.key.as_deref()?.strip_prefix("scan-")?.parse().ok()?;
            Some((e.rect, idx))
        })
        .collect();
    assert_eq!(cells.len(), 5, "every scan drew a cell");
    cells.sort_by(|a, b| {
        a.0[1]
            .partial_cmp(&b.0[1])
            .unwrap()
            .then(a.0[0].partial_cmp(&b.0[0]).unwrap())
    });
    assert_eq!(
        cells
            .iter()
            .map(|(_, idx)| by_index[idx])
            .collect::<Vec<_>>(),
        model.items.iter().map(|i| i.role).collect::<Vec<_>>(),
        "the grid draws cells in the model's role order"
    );
}

/// The fullscreen scans viewer opens over the shell on the first scan, captions it with
/// role + dimensions + position, fits a wide scan to the viewport without upscaling it past
/// native, disables Previous at the first page (its click is absorbed, not a backdrop
/// close), advances and clamps with Next, and closes on both the Close button and a
/// backdrop press.
#[test]
fn scans_viewer_opens_fits_captions_navigates_and_closes() {
    use rune::{Env, Runtime};
    use soul_player_host::SideRole;
    let _locale = crate::config::use_test_locale("en");

    let host = PlayerHandle::offline();
    let root = e2e_lib_dir("scans_viewer");
    // Embedded cover art, so both side images are genuine scans (nothing dropped).
    test_fixtures::put(
        &root,
        "Album/01.flac",
        &test_fixtures::flac_with_comments_and_art(&[
            "ALBUM=A",
            "ARTIST=B",
            "TITLE=T",
            "TRACKNUMBER=1",
        ]),
    );
    // A very wide front and a very tall back: both must fit the viewport, and the small
    // wide one must not upscale past its 120x40 native pixels.
    test_fixtures::put(
        &root,
        "Album/front.jpg",
        &scan_fixture_raster(120, 40, [200, 60, 60], image::ImageFormat::Jpeg),
    );
    test_fixtures::put(
        &root,
        "Album/back.jpg",
        &scan_fixture_raster(40, 120, [60, 60, 200], image::ImageFormat::Jpeg),
    );
    host.set_sources(&[(root, true)]).expect("scan");

    let mut s = State::new(host);
    let album = s
        .library
        .iter()
        .find_map(|t| t.album_ref)
        .expect("a durable album ref");
    let model = s.scan_model(&album).expect("the album has image scans");
    assert_eq!(
        model.items.iter().map(|i| i.role).collect::<Vec<_>>(),
        vec![SideRole::Front, SideRole::Back],
        "front sorts before back"
    );

    // Pre-warm the full-size textures through the media pool (schedule, `settle`, then block on
    // `wait`), so the viewer renders a real image, not the decoding placeholder.
    s.media.wire(std::sync::Arc::new(|| {}));
    s.media.rebind_library(&s.host);
    let want = media::DisplaySize {
        px: 2048.0,
        scale: 2.0,
    };
    for it in &model.items {
        let _ = s.media.scan_image(it, album, want);
    }
    s.media.settle();
    for it in &model.items {
        if let Some(img) = s.media.scan_image(it, album, want).full {
            let _ = img.wait();
            assert!(img.error().is_none(), "the {:?} scan decoded", it.role);
        }
    }

    // `views::scans::overlay` actually renders through `media` (the wrapper), not the old
    // `s.media`: wire + rebind it the same way `scenes::scene_album_scans` does (a `--scene` runs
    // before `setup_art` wires/rebinds it too), then warm every scan's full-size texture through
    // `warm_scan_for_scene` so the viewer's `scan_image` call resolves to a decoded frame instead
    // of the placeholder.
    s.media.wire(std::sync::Arc::new(|| {}));
    s.media.rebind_library(&s.host);
    let want_v2 = media::DisplaySize {
        px: 2048.0,
        scale: 2.0,
    };
    for it in &model.items {
        warm_scan_for_scene(&s, album, it, want_v2);
    }

    s.open_album = Some(AlbumRef {
        key: 0,
        name: "A".into(),
        album: Some(album),
    });
    s.route = Route::Album;
    open_scans_viewer(&mut s, album, 0);
    // This test pins the contain-fit GEOMETRY, which is defined at the reference fit (zoom 1.0).
    // A scan OPENS a touch under fit (`SCAN_ZOOM_DEFAULT`) for a breathing margin, so force 1.0
    // here to assert the fit math itself rather than the open-zoom margin.
    if let Some(vv) = s.scans_viewer.as_mut() {
        vv.zoom = 1.0;
    }

    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let win = (1100.0f32, 720.0f32);
    let mut rt = Runtime::new(s, view, win, env);
    rt.set_live_waker(std::sync::Arc::new(|| {}));
    rt.frame(0.0);
    rt.frame(0.0);

    assert!(
        rt.find("scans-viewer").is_some(),
        "the viewer overlay renders over the shell when open"
    );
    // The grid stays MOUNTED while the viewer is open (so the album page's height, and its
    // scroll offset, never collapse), but each cell is an inert box: no image surface to
    // bleed through the scrim, not focusable, no press to steal hits. Guards both the
    // no-bleed-through and the no-scroll-jump fixes from a silent regression.
    let grid_cell = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("scan-0"))
        .expect("the grid cell stays mounted behind the open viewer");
    assert!(
        !grid_cell.focusable,
        "the mounted grid cell is inert while the viewer is open (no hit target)"
    );
    let caption = rt
        .elements()
        .iter()
        .find_map(|e| e.text.as_deref().filter(|t| t.starts_with("Front")))
        .map(str::to_string);
    assert_eq!(
        caption.as_deref(),
        Some("Front \u{00b7} 120\u{00d7}40 \u{00b7} 1 / 2"),
        "the caption is role, dimensions, then 'i / n'"
    );

    // At rest (zoom 1) the WHOLE scan is shown (contain), scaled as large as fits with no
    // overflow. The front scan is 120x40 (wide), so it fills the full window WIDTH and is
    // letterboxed in height, undistorted and uncropped (never upscaled past the window, but no
    // native-size cap either, so even this small scan grows to fill).
    let img = rt
        .elements()
        .iter()
        .find(|e| e.key.as_deref() == Some("scan-image"))
        .expect("the scan image renders")
        .rect;
    assert!(
        img[0] >= -1.0
            && img[1] >= -1.0
            && img[0] + img[2] <= win.0 + 1.0
            && img[1] + img[3] <= win.1 + 1.0,
        "the scan fits within the window, no overflow: {img:?}"
    );
    assert!(
        (img[2] - win.0).abs() <= 1.0,
        "the wide scan fills the full window width: {img:?}"
    );
    assert!(
        img[3] < win.1 - 1.0 && (img[3] - img[2] / 3.0).abs() <= 2.0,
        "and is letterboxed in height at its own 3:1 aspect (whole scan, undistorted): {img:?}"
    );

    // The stage fills the WHOLE window (so a zoom can reach every edge, no inset crop); the
    // controls float over it as pinned overlays rather than insetting the image.
    let stage_rect = rt
        .elements()
        .iter()
        .find(|e| e.key.as_deref() == Some("scan-stage"))
        .expect("the stage renders")
        .rect;
    assert!(
        stage_rect[0] <= 0.5
            && stage_rect[1] <= 0.5
            && stage_rect[2] >= win.0 - 1.0
            && stage_rect[3] >= win.1 - 1.0,
        "the scan stage fills the whole window: {stage_rect:?}"
    );
    for key in [
        "scan-top-scrim",
        "scan-bottom-scrim",
        "scan-left-slot",
        "scan-right-slot",
    ] {
        assert!(
            rt.find(key).is_some(),
            "{key} floats over the full-window image"
        );
    }

    // On the first page the Previous arrow is HIDDEN entirely (not greyed), so there is no dead
    // control to press; Next is present (two scans).
    assert!(
        rt.find("scans.prev").is_none(),
        "no Previous arrow on the first scan"
    );
    assert!(
        rt.find("scans.next").is_some(),
        "Next is present on the first of two scans"
    );
    // Next advances to the last page.
    click_key(&mut rt, "scans.next");
    assert_eq!(
        rt.state.scans_viewer.map(|v| v.cur),
        Some(1),
        "Next advances to the second scan"
    );
    // On the last page the Next arrow is HIDDEN (no clamp-click to make), and Previous is present.
    assert!(
        rt.find("scans.next").is_none(),
        "no Next arrow on the last scan"
    );
    assert!(
        rt.find("scans.prev").is_some(),
        "Previous is present on the last of two scans"
    );

    // The Close button closes the viewer.
    click_key(&mut rt, "scan-close");
    assert!(
        rt.state.scans_viewer.is_none(),
        "the Close button closes the viewer"
    );

    // A press on the dimmed backdrop (top-left, away from every control) closes it too.
    rt.update(|s, _| open_scans_viewer(s, album, 0));
    rt.frame(0.0);
    assert!(rt.find("scans-viewer").is_some(), "the viewer re-opened");
    rt.pointer_move(8.0, 8.0);
    rt.pointer_down(8.0, 8.0);
    rt.pointer_up(8.0, 8.0);
    rt.frame(0.0);
    assert!(
        rt.state.scans_viewer.is_none(),
        "a backdrop press closes the viewer"
    );

    // REGRESSION: the Close button must sit BELOW the title-bar band, so the window's caption
    // close button (drawn in that top band and taking the press first) no longer intercepts
    // it. Re-open and check the button's top is at or below `titlebar::HEIGHT`.
    rt.update(|s, _| open_scans_viewer(s, album, 0));
    rt.frame(0.0);
    let close_y = rt
        .elements()
        .iter()
        .find(|e| e.key.as_deref() == Some("scan-close"))
        .expect("the close button renders")
        .rect[1];
    assert!(
        close_y >= crate::views::titlebar::HEIGHT - 0.5,
        "the Close button clears the {}pt title-bar band (y={close_y})",
        crate::views::titlebar::HEIGHT
    );

    // REGRESSION: a press in the CENTER stage area (on / around the fitted image, not a
    // control) closes the viewer too. The stage's drag gesture would otherwise swallow the
    // backdrop press there, so the top-left press above (which bubbles to the root scrim)
    // never exercised the stage. Un-zoomed (the default), so the tap dismisses.
    let (cx, cy) = (win.0 / 2.0, win.1 / 2.0);
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(0.0);
    assert!(
        rt.state.scans_viewer.is_none(),
        "a press on the center stage backdrop closes the viewer"
    );
}

/// With NO embedded cover art, the album header shows an external cover FILE (`front.jpg`),
/// which is also one of the album's side-file images. The Scans grid drops that one side so
/// the same picture is not shown twice (header + grid): the host resolves it as the cover
/// side, the model excludes it, and the remaining scans stay. (The embedded-cover case,
/// where every side survives, is exercised by every other scans fixture here.)
#[test]
fn the_album_cover_side_file_is_excluded_from_the_scans_model() {
    use soul_player_host::SideRole;
    let host = PlayerHandle::offline();
    let root = e2e_lib_dir("scans_cover_excluded");
    // No embedded art: the displayed cover resolves to the external `front.jpg`.
    test_fixtures::put(
        &root,
        "Album/01.flac",
        &test_fixtures::flac_with_comments(&["ALBUM=A", "ARTIST=B", "TITLE=T", "TRACKNUMBER=1"]),
    );
    test_fixtures::put(
        &root,
        "Album/front.jpg",
        &scan_fixture_raster(60, 60, [200, 60, 60], image::ImageFormat::Jpeg),
    );
    test_fixtures::put(
        &root,
        "Album/booklet.png",
        &scan_fixture_raster(40, 56, [60, 200, 60], image::ImageFormat::Png),
    );
    // Distinct dimensions from the 60x60 `front.jpg` cover so the content-aware cover drop (which
    // removes byte-identical COPIES of the header cover) keeps this genuinely-different Back scan:
    // a solid-color JPEG of a given size encodes to the same byte length regardless of color.
    test_fixtures::put(
        &root,
        "Album/back.jpg",
        &scan_fixture_raster(62, 62, [60, 60, 200], image::ImageFormat::Jpeg),
    );
    host.set_sources(&[(root, true)]).expect("scan");

    let s = State::new(host);
    let album = s
        .library
        .iter()
        .find_map(|t| t.album_ref)
        .expect("the staged album has a durable ref");
    // The host resolves `front.jpg` as the album's displayed cover side file.
    assert!(
        s.host.album_cover_side_index(album).is_some(),
        "the external front.jpg is the album's cover side file"
    );
    let model = s
        .scan_model(&album)
        .expect("the album still has non-cover scans");
    assert!(
        model.items.iter().all(|i| i.role != SideRole::Front),
        "the Front cover side is dropped from the grid (shown only in the header)"
    );
    assert_eq!(
        model.items.len(),
        2,
        "the two non-cover scans (Booklet, Back) remain in the grid"
    );
}

/// Opening (then closing) the fullscreen viewer must NOT jump the album page back to the
/// top: the grid stays mounted, so the content height, and the scroll offset, hold. Scroll
/// the album down, open a scan, close it, and assert a top anchor sits at the SAME scrolled
/// position it did before (the Task-5 grid-drop collapsed the height and reset the scroll).
#[test]
fn opening_the_viewer_preserves_the_album_scroll_offset() {
    use rune::{Env, Runtime};
    let (mut s, album) = scan_album_state("scroll_preserve");
    s.open_album = Some(AlbumRef {
        key: 0,
        name: "A".into(),
        album: Some(album),
    });
    s.route = Route::Album;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    // A short window, so the hero + tracklist + Scans grid overflow it and can scroll.
    let mut rt = Runtime::new(s, view, (640.0, 240.0), env);
    rt.set_live_waker(std::sync::Arc::new(|| {}));
    rt.frame(0.0);
    rt.frame(0.0);
    let anchor = |rt: &rune::Runtime<State>| {
        rt.find("album-play-all")
            .expect("the Play-All anchor is mounted")
            .1
    };
    let y0 = anchor(&rt);
    // Scroll the album content down to its lower rows (deterministic, no wheel direction).
    rt.update(|_s: &mut State, tx: &mut Tx| tx.scroll_to_y("album-detail-content", 160.0));
    rt.settle_all();
    rt.frame(0.0);
    let y1 = anchor(&rt);
    assert!(
        (y1 - y0).abs() > 20.0,
        "the album page actually scrolled (y0={y0}, y1={y1})"
    );
    // Open the viewer on the first scan, then close it; the grid stays mounted throughout.
    rt.update(|s, _| open_scans_viewer(s, album, 0));
    rt.settle_all();
    rt.frame(0.0);
    rt.frame(0.0);
    rt.update(|s, _| close_scans_viewer(s));
    rt.settle_all();
    rt.frame(0.0);
    rt.frame(0.0);
    let y2 = anchor(&rt);
    assert!(
        (y2 - y1).abs() < 1.0,
        "the album scroll is preserved across open->close, not reset to the top \
             (y1={y1}, y2={y2})"
    );
}

/// A `State` whose single album is a staged three-scan gallery (Front, Booklet, Back, in
/// that role order), with the scan-art cache wired so a headless request decodes inline and
/// caches (letting the prefetch and key tests assert on `cur` and cached neighbours). Returns
/// the state and the album's durable ref.
fn scan_album_state(tag: &str) -> (State, soul_player_host::AlbumUidRef) {
    let host = PlayerHandle::offline();
    let root = e2e_lib_dir(tag);
    // Embedded cover art, so `front.jpg` is a genuine scan (the gallery drops the
    // cover only when it is a SIDE-FILE image; an embedded cover drops nothing).
    test_fixtures::put(
        &root,
        "Album/01.flac",
        &test_fixtures::flac_with_comments_and_art(&[
            "ALBUM=A",
            "ARTIST=B",
            "TITLE=T",
            "TRACKNUMBER=1",
        ]),
    );
    test_fixtures::put(
        &root,
        "Album/front.jpg",
        &scan_fixture_raster(60, 60, [200, 60, 60], image::ImageFormat::Jpeg),
    );
    test_fixtures::put(
        &root,
        "Album/booklet.png",
        &scan_fixture_raster(40, 56, [60, 200, 60], image::ImageFormat::Png),
    );
    // Distinct dimensions from `front.jpg` so the content-dedup (keyed on `(size, dims)` when
    // the local scan computes no content hash) keeps this a separate scan: a solid-color JPEG
    // of a given size encodes to the same byte length regardless of color, so two 60x60 JPEGs
    // would otherwise collapse to one.
    test_fixtures::put(
        &root,
        "Album/back.jpg",
        &scan_fixture_raster(62, 62, [60, 60, 200], image::ImageFormat::Jpeg),
    );
    host.set_sources(&[(root, true)]).expect("scan");
    let mut s = State::new(host);
    let album = s
        .library
        .iter()
        .find_map(|t| t.album_ref)
        .expect("the staged album has a durable ref");
    // Wire the media cache so a headless request schedules on the pool and `finish` can
    // upload; without a wired `ImageCache`, `finish` drops every decode and nothing warms. A
    // test that needs the decode to have LANDED calls `s.media.settle()` (or, for a
    // specific request, `settle_until_warmed`) after scheduling, and also binds the store via
    // `s.media.rebind_library(&s.host)` (this helper only wires the GPU upload side).
    s.media.wire(std::sync::Arc::new(|| {}));
    (s, album)
}

/// With the viewer OPEN, the arrows page Previous/Next (clamping at the ends), Home/End jump
/// to the first/last scan, and Escape closes it, each consumed by `handle_key` BEFORE the
/// transport Left/Right (seek) arms. The direct `handle_key` call isolates the handler logic
/// from focus traversal (the live-runtime path is covered separately).
#[test]
fn viewer_arrows_step_clamp_home_end_and_esc_before_the_transport_arms() {
    let (mut s, album) = scan_album_state("viewer_keys");
    let len = s.scan_model(&album).expect("image scans").items.len();
    assert!(len >= 3, "the fixture has at least three scans, got {len}");
    open_scans_viewer(&mut s, album, 0);
    let mut tx = Tx::default();
    let kev = |k: Key| KeyEvent {
        key: k,
        mods: Mods::default(),
    };

    // Right steps forward and is consumed by the open viewer (not the transport).
    assert!(
        handle_key(&mut s, &kev(Key::Right), &mut tx),
        "Right is consumed by the open viewer"
    );
    assert_eq!(s.scans_viewer.unwrap().cur, 1);
    assert!(handle_key(&mut s, &kev(Key::Left), &mut tx));
    assert_eq!(s.scans_viewer.unwrap().cur, 0);
    // Left clamps at the first page (no wrap).
    assert!(handle_key(&mut s, &kev(Key::Left), &mut tx));
    assert_eq!(
        s.scans_viewer.unwrap().cur,
        0,
        "Left clamps at the first scan"
    );
    // End jumps to the last, a further Right clamps there, Home returns to the first.
    assert!(handle_key(&mut s, &kev(Key::End), &mut tx));
    assert_eq!(s.scans_viewer.unwrap().cur, len - 1);
    assert!(handle_key(&mut s, &kev(Key::Right), &mut tx));
    assert_eq!(
        s.scans_viewer.unwrap().cur,
        len - 1,
        "Right clamps at the last scan"
    );
    assert!(handle_key(&mut s, &kev(Key::Home), &mut tx));
    assert_eq!(s.scans_viewer.unwrap().cur, 0);
    // Escape closes the viewer.
    assert!(handle_key(&mut s, &kev(Key::Escape), &mut tx));
    assert!(s.scans_viewer.is_none(), "Escape closes the viewer");
}

/// The viewer hides the chevron at each end: no left arrow on the first scan, no right arrow on
/// the last, both in the middle (where "first/last" is 0 / n-1 of this album's scan set).
#[test]
fn scan_viewer_hides_the_arrow_at_each_end() {
    let (mut s, album) = scan_album_state("viewer_arrows_hidden");
    let len = s.scan_model(&album).expect("image scans").items.len();
    assert!(len >= 3, "need a first, middle and last scan, got {len}");
    s.open_album = Some(AlbumRef {
        key: 0,
        name: "A".into(),
        album: Some(album),
    });
    s.route = Route::Album;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0f32, 720.0f32), env);
    rt.set_live_waker(std::sync::Arc::new(|| {}));

    // First scan: left arrow absent, right present.
    rt.update(move |s: &mut State, _| crate::open_scans_viewer(s, album, 0));
    rt.frame(0.0);
    rt.frame(0.0);
    assert!(
        rt.find("scans.prev").is_none(),
        "first scan hides the left arrow"
    );
    assert!(
        rt.find("scans.next").is_some(),
        "first scan keeps the right arrow"
    );
    // A middle scan: both arrows.
    rt.update(move |s: &mut State, _| crate::open_scans_viewer(s, album, 1));
    rt.frame(0.0);
    rt.frame(0.0);
    assert!(
        rt.find("scans.prev").is_some() && rt.find("scans.next").is_some(),
        "a middle scan shows both arrows"
    );
    // Last scan: right arrow absent, left present.
    rt.update(move |s: &mut State, _| crate::open_scans_viewer(s, album, len - 1));
    rt.frame(0.0);
    rt.frame(0.0);
    assert!(
        rt.find("scans.prev").is_some(),
        "last scan keeps the left arrow"
    );
    assert!(
        rt.find("scans.next").is_none(),
        "last scan hides the right arrow"
    );
}

/// Zoom + pan are per-viewing and restart at the open zoom: opening a scan is `SCAN_ZOOM_DEFAULT`
/// (a touch under fit, so the whole scan has a breathing margin), and paging (arrows / Home / End)
/// resets zoom to that and pan to the origin. The bare `0` key also resets, and `+` zooms in.
#[test]
fn scan_viewer_zoom_resets_to_default_on_navigate() {
    let (mut s, album) = scan_album_state("viewer_zoom_reset");
    let len = s.scan_model(&album).expect("image scans").items.len();
    assert!(len >= 3);
    open_scans_viewer(&mut s, album, 1);
    assert_eq!(
        s.scans_viewer.unwrap().zoom,
        crate::SCAN_ZOOM_DEFAULT,
        "opening a scan starts at the default zoom"
    );
    assert_eq!(s.scans_viewer.unwrap().pan, [0.0, 0.0]);

    // Zoom + pan, then page right: both reset.
    if let Some(vv) = s.scans_viewer.as_mut() {
        vv.zoom = 2.0;
        vv.pan = [40.0, -30.0];
    }
    assert!(viewer_key(&mut s, &Key::Right, false));
    assert_eq!(
        s.scans_viewer.unwrap().zoom,
        crate::SCAN_ZOOM_DEFAULT,
        "paging resets zoom to the default"
    );
    assert_eq!(s.scans_viewer.unwrap().pan, [0.0, 0.0], "paging resets pan");

    // Home resets too.
    if let Some(vv) = s.scans_viewer.as_mut() {
        vv.zoom = 3.0;
        vv.pan = [5.0, 5.0];
    }
    assert!(viewer_key(&mut s, &Key::Home, false));
    assert_eq!(s.scans_viewer.unwrap().zoom, crate::SCAN_ZOOM_DEFAULT);

    // The bare `0` key resets; `+` zooms in (both consumed).
    if let Some(vv) = s.scans_viewer.as_mut() {
        vv.zoom = 4.0;
    }
    assert!(viewer_key(&mut s, &Key::Text("0".to_string()), false));
    assert_eq!(
        s.scans_viewer.unwrap().zoom,
        crate::SCAN_ZOOM_DEFAULT,
        "the 0 key resets zoom to the default"
    );
    assert!(viewer_key(&mut s, &Key::Text("+".to_string()), false));
    assert!(
        s.scans_viewer.unwrap().zoom > crate::SCAN_ZOOM_DEFAULT,
        "the + key zooms in"
    );
}

/// Keyboard zoom keeps the viewport CENTRE fixed: `+`/`-` scale the pan offset by the same zoom
/// ratio they apply (mirroring the wheel), so a zoom after a pan grows/shrinks about the middle
/// rather than drifting. Zooming to or below fit (`<= 1.0`) snaps pan back to the origin.
#[test]
fn scan_viewer_keyboard_zoom_scales_pan_about_the_centre() {
    let (mut s, album) = scan_album_state("viewer_zoom_center");
    open_scans_viewer(&mut s, album, 0);
    // From a panned, zoomed-in state, `+` multiplies both zoom and pan by SCAN_ZOOM_STEP.
    if let Some(vv) = s.scans_viewer.as_mut() {
        vv.zoom = 1.0;
        vv.pan = [8.0, -4.0];
    }
    assert!(viewer_key(&mut s, &Key::Text("+".to_string()), false));
    let v = s.scans_viewer.unwrap();
    assert!(
        (v.zoom - crate::SCAN_ZOOM_STEP).abs() < 1e-4,
        "zoomed one step in"
    );
    assert!(
        (v.pan[0] - 8.0 * crate::SCAN_ZOOM_STEP).abs() < 1e-3
            && (v.pan[1] - (-4.0) * crate::SCAN_ZOOM_STEP).abs() < 1e-3,
        "pan scaled by the same ratio, so the centre stays put"
    );
    // Zooming back out to/below fit clears the pan entirely (no panning an un-overflowing scan).
    if let Some(vv) = s.scans_viewer.as_mut() {
        vv.zoom = 1.0;
        vv.pan = [10.0, 10.0];
    }
    assert!(viewer_key(&mut s, &Key::Text("-".to_string()), false));
    assert_eq!(
        s.scans_viewer.unwrap().pan,
        [0.0, 0.0],
        "zooming to/below fit resets pan"
    );
}

/// `clamp_scan_zoom` coerces a zoom factor to the legal range, with non-finite falling back to
/// fit (1.0).
#[test]
fn clamp_scan_zoom_coerces_to_the_legal_range() {
    assert_eq!(
        crate::clamp_scan_zoom(0.1),
        crate::SCAN_ZOOM_MIN,
        "below min clamps up"
    );
    assert_eq!(
        crate::clamp_scan_zoom(99.0),
        crate::SCAN_ZOOM_MAX,
        "above max clamps down"
    );
    assert_eq!(crate::clamp_scan_zoom(1.0), 1.0, "in range is unchanged");
    assert_eq!(
        crate::clamp_scan_zoom(f32::NAN),
        1.0,
        "NaN falls back to fit"
    );
    assert_eq!(
        crate::clamp_scan_zoom(f32::INFINITY),
        1.0,
        "infinity falls back to fit"
    );
}

/// `scan_zoom_pan` keeps the content under the anchor fixed as the zoom changes. A CENTRE anchor
/// (the keyboard's) reduces to scaling the pan by the zoom ratio; an off-centre anchor (the
/// wheel's cursor) adjusts the pan so the pointed-at point does not move; a degenerate old zoom is
/// a no-op.
#[test]
fn scan_zoom_pan_holds_the_anchor_fixed() {
    // Centre anchor: pan just scales by the ratio (2x here), so a centred zoom stays centred.
    assert_eq!(
        crate::scan_zoom_pan([10.0, 20.0], 1.0, 2.0, [0.0, 0.0]),
        [20.0, 40.0],
        "a centre anchor scales the pan by the zoom ratio"
    );
    // Cursor anchor: the content under the pointer must stay under it. Before the zoom the content
    // under `anchor` is `(anchor - pan) / old`; after, it must satisfy `anchor == new * u + pan'`.
    let (pan, old, new, anchor) = ([12.0, -8.0], 1.5, 3.0, [140.0, -60.0]);
    let new_pan = crate::scan_zoom_pan(pan, old, new, anchor);
    let u = [(anchor[0] - pan[0]) / old, (anchor[1] - pan[1]) / old];
    assert!(
        (new * u[0] + new_pan[0] - anchor[0]).abs() < 1e-3
            && (new * u[1] + new_pan[1] - anchor[1]).abs() < 1e-3,
        "the pointed-at content stays under the cursor: {new_pan:?}"
    );
    // A zero / non-finite old zoom can't form a ratio, so the pan is left untouched.
    assert_eq!(
        crate::scan_zoom_pan([5.0, 5.0], 0.0, 2.0, [3.0, 3.0]),
        [5.0, 5.0],
        "a degenerate old zoom leaves the pan unchanged"
    );
}

/// `viewer_key` is inert when the viewer is CLOSED, so Left/Right/Esc are not stolen and reach
/// the transport/other handlers; and a Ctrl-chorded arrow stays the transport's even with the
/// viewer open (prev/next track, not a page move).
#[test]
fn viewer_keys_are_not_stolen_when_closed_or_ctrl_chorded() {
    let (mut s, album) = scan_album_state("viewer_closed");
    assert!(s.scans_viewer.is_none());
    // Closed: the viewer consumes nothing.
    for key in [Key::Left, Key::Right, Key::Escape, Key::Home, Key::End] {
        assert!(
            !viewer_key(&mut s, &key, false),
            "{key:?} is not the closed viewer's"
        );
    }
    assert!(s.scans_viewer.is_none());
    // Through `handle_key`, Escape is NOT swallowed by the closed viewer; it falls through to
    // the Back action (its default Escape / Backspace binding), which consumes it and steps
    // back. The point here is that the CLOSED viewer does not steal Escape.
    let mut tx = Tx::default();
    assert!(
        handle_key(
            &mut s,
            &KeyEvent {
                key: Key::Escape,
                mods: Mods::default()
            },
            &mut tx
        ),
        "Escape with the viewer closed is handled by the Back action, not the viewer"
    );
    assert!(
        s.scans_viewer.is_none(),
        "Escape did not open or touch the closed viewer"
    );

    // Open on the middle scan: a Ctrl-chorded Left is left to the transport, not a page move.
    open_scans_viewer(&mut s, album, 1);
    assert!(
        !viewer_key(&mut s, &Key::Left, true),
        "Ctrl+Left is the transport's, not the viewer's"
    );
    assert_eq!(
        s.scans_viewer.unwrap().cur,
        1,
        "a Ctrl-chorded arrow does not page the viewer"
    );
}

/// With `wrap` set, the arrows wrap past the ends instead of clamping (the reachable future
/// toggle; `wrap` defaults `false`).
#[test]
fn viewer_arrows_wrap_when_wrap_is_set() {
    let (mut s, album) = scan_album_state("viewer_wrap");
    let len = s.scan_model(&album).expect("image scans").items.len();
    open_scans_viewer(&mut s, album, 0);
    s.scans_viewer.as_mut().unwrap().wrap = true;
    // Left from the first wraps to the last.
    assert!(viewer_key(&mut s, &Key::Left, false));
    assert_eq!(
        s.scans_viewer.unwrap().cur,
        len - 1,
        "wrap: Left from the first scan goes to the last"
    );
    // Right from the last wraps back to the first.
    assert!(viewer_key(&mut s, &Key::Right, false));
    assert_eq!(
        s.scans_viewer.unwrap().cur,
        0,
        "wrap: Right from the last scan goes to the first"
    );
}

/// A page move warms the new page and both its in-range neighbours (`prefetch_viewer`), and at
/// the ends it clamps rather than requesting an out-of-range index.
#[test]
fn a_viewer_move_prefetches_in_range_neighbours() {
    let (mut s, album) = scan_album_state("viewer_prefetch");
    let model = s.scan_model(&album).expect("image scans");
    let len = model.items.len();
    assert!(len >= 3, "need at least three scans to have two neighbours");
    // `prefetch_viewer` now warms through `media` (the wrapper), not the old `s.media`: wire +
    // rebind it the same way `scenes::warm_scan_for_scene` does, so its `scan_image` calls
    // actually schedule a decode instead of hitting the unwired/store-less no-op path.
    s.media.wire(std::sync::Arc::new(|| {}));
    s.media.rebind_library(&s.host);
    // The faithful, non-scheduling warmth probe (the old `s.media.cached(key, Full)`): has the
    // prefetch's decode for item `i` LANDED via `settle`? `warmed_for_test` reads only what the
    // pool actually completed (recorded in `MediaCache::land`), so the probe never itself warms a
    // neighbour. Going through `scan_image` instead would `store.get` a cold entry, schedule a
    // fresh decode, and race `settle` under full-suite parallel load - masking a broken prefetch
    // and flaking intermittently.
    let scan_req = |i: usize| media::MediaRequest::Scan {
        source_uid: album.source_uid,
        album_uid: album.album_uid,
        index: model.items[i].index,
    };
    let is_warm = |st: &State, i: usize| st.media.warmed_for_test(&scan_req(i));

    open_scans_viewer(&mut s, album, 0);
    // Step to the middle: the current page and both neighbours (0, 1, 2) warm. The prefetch
    // schedules on the pool (no `app_handle` here), so `settle` lands the decodes before the
    // cache assertions.
    assert!(viewer_key(&mut s, &Key::Right, false));
    assert_eq!(s.scans_viewer.unwrap().cur, 1);
    // Pump until the three scheduled decodes LAND (not a single `settle`, whose quiet-pump
    // early-exit can return before a load-starved pool starts them - the residual flake source).
    s.media.settle_until_warmed(
        &[scan_req(0), scan_req(1), scan_req(2)],
        std::time::Duration::from_secs(10),
    );
    for i in 0..3 {
        assert!(is_warm(&s, i), "a step warms neighbour {i}");
    }

    // Jump to the last page: it clamps (never requests index `len`) and still warms the last
    // page and its left neighbour.
    assert!(viewer_key(&mut s, &Key::End, false));
    assert_eq!(s.scans_viewer.unwrap().cur, len - 1);
    s.media.settle_until_warmed(
        &[scan_req(len - 2), scan_req(len - 1)],
        std::time::Duration::from_secs(10),
    );
    assert!(is_warm(&s, len - 1), "the last page is warm");
    assert!(
        is_warm(&s, len - 2),
        "the last page's left neighbour is warm"
    );
}

/// End-to-end through the real `Runtime::key` dispatch: the OPEN viewer (whose modal
/// auto-focuses a control) still pages from the arrows and Home/End and closes on Escape,
/// because the overlay owns those keys on its own `on_key` ahead of the focus group's
/// button-to-button traversal. Once closed, the keys are no longer the viewer's.
#[test]
fn the_open_viewer_navigates_and_closes_from_the_keyboard_via_the_runtime() {
    use rune::{Env, Runtime};
    let _locale = crate::config::use_test_locale("en");
    let (mut s, album) = scan_album_state("viewer_rt_keys");
    let len = s.scan_model(&album).expect("image scans").items.len();
    s.open_album = Some(AlbumRef {
        key: 0,
        name: "A".into(),
        album: Some(album),
    });
    s.route = Route::Album;
    open_scans_viewer(&mut s, album, 0);

    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    // Wire `AppSpec::on_key` so keys route exactly as the live app (Runtime::new does not).
    rt.on_key = Some(handle_key);
    rt.set_live_waker(std::sync::Arc::new(|| {}));
    rt.frame(0.0);
    rt.frame(0.0);
    assert!(rt.find("scans-viewer").is_some(), "the viewer is open");

    let press = |rt: &mut Runtime<State>, k: Key| {
        rt.key(KeyEvent {
            key: k,
            mods: Mods::default(),
        });
        rt.frame(0.0);
    };
    // Right pages forward even though a control is focused (overlay `on_key` wins over the
    // focus group's own arrow traversal between the Prev/Next/Close buttons).
    press(&mut rt, Key::Right);
    assert_eq!(
        rt.state.scans_viewer.map(|v| v.cur),
        Some(1),
        "Right pages the gallery, not the focus ring"
    );
    press(&mut rt, Key::End);
    assert_eq!(
        rt.state.scans_viewer.map(|v| v.cur),
        Some(len - 1),
        "End jumps to the last scan"
    );
    press(&mut rt, Key::Home);
    assert_eq!(
        rt.state.scans_viewer.map(|v| v.cur),
        Some(0),
        "Home jumps to the first scan"
    );
    press(&mut rt, Key::Left);
    assert_eq!(
        rt.state.scans_viewer.map(|v| v.cur),
        Some(0),
        "Left clamps at the first scan"
    );
    press(&mut rt, Key::Escape);
    assert!(rt.state.scans_viewer.is_none(), "Escape closes the viewer");

    // Closed, the viewer no longer owns Left/Right: a press falls through to the transport
    // (a no-op offline) and does not reopen the viewer.
    press(&mut rt, Key::Right);
    assert!(
        rt.state.scans_viewer.is_none(),
        "a closed viewer does not swallow or reopen on Right"
    );
}

/// DIAGNOSTIC (not an assertion): probe a named album's scan SIDES and scan MODEL against the
/// real library, to tell whether "no scans in Now Playing" is a genuinely scan-less album or a
/// resolution bug. Point it with `SOUL_AUDIO_PLAYER_FOLDER` (default `E:/audio-library`) and
/// `SOUL_PROBE_ALBUM` (default `"ants from up there"`):
///   cargo test --manifest-path app/Cargo.toml probe_album_scans -- --ignored --nocapture
#[test]
#[ignore]
fn probe_album_scans() {
    let _g = config::use_test_config_dir();
    let src = std::env::var_os("SOUL_AUDIO_PLAYER_FOLDER")
        .map_or_else(|| PathBuf::from("E:/audio-library"), PathBuf::from);
    if !src.is_dir() {
        eprintln!("SKIP probe_album_scans: {} absent", src.display());
        return;
    }
    let needle = std::env::var("SOUL_PROBE_ALBUM")
        .unwrap_or_else(|_| "ants from up there".to_string())
        .to_lowercase();
    let host = PlayerHandle::offline();
    host.set_sources(&[(src, true)]).expect("scan the library");
    let s = State::new(host);
    let Some(track) = s.library.iter().find(|t| {
        t.album
            .as_deref()
            .is_some_and(|a| a.to_lowercase().contains(&needle))
    }) else {
        eprintln!(
            "probe: no track whose album contains {needle:?} (library has {} tracks)",
            s.library.len()
        );
        return;
    };
    eprintln!(
        "probe: title={:?} album={:?} artist={:?} album_key={} album_ref={:?}",
        track.title, track.album, track.artist, track.album_key, track.album_ref
    );
    let Some(aref) = track.album_ref else {
        eprintln!("probe: track has NO album_ref -> Now Playing scans_strip returns None");
        return;
    };
    let sides = s.host.album_side_views(aref);
    let images = sides
        .iter()
        .filter(|v| v.kind == soul_player_host::SideKind::Image)
        .count();
    eprintln!(
        "probe: album_side_views total={} image_sides={}",
        sides.len(),
        images
    );
    match s.scan_model(&aref) {
        Some(m) => eprintln!(
            "probe: scan_model = Some (items={}, multi_disc={}) -> Now Playing SHOULD show scans",
            m.items.len(),
            m.multi_disc
        ),
        None => eprintln!(
            "probe: scan_model = None (only the cover / no extra scans) -> nothing to show"
        ),
    }
    // What sits ABOVE the scans in the context column: the "More from {artist}" grid.
    let artist_name = track
        .album_artist
        .as_deref()
        .filter(|a| !a.is_empty())
        .or(track.artist.as_deref())
        .map(str::to_string);
    if let Some(name) = artist_name {
        let artists = s.grouped_artists();
        if let Some(a) = artists.iter().find(|a| a.name == name) {
            let disco = s.artist_discography(&a.name, a.ids(), s.album_year);
            let others = disco
                .iter()
                .filter(|alb| alb.key != track.album_key)
                .count();
            eprintln!(
                "probe: artist {:?} discography={} other_albums(more-from)={}",
                a.name,
                disco.len(),
                others
            );
        } else {
            eprintln!("probe: artist {name:?} not found in grouped_artists");
        }
    }
}

/// DIAGNOSTIC: run a named album's scans through the media store exactly as the Now Playing
/// cell does (wire + rebind + `scan_image` at the strip's cell size + settle + wait), and
/// report whether each decodes. Tells apart "scan never decodes" (a decode/format/path bug)
/// from a layout issue. `SOUL_AUDIO_PLAYER_FOLDER` default `E:/audio-library`, `SOUL_PROBE_ALBUM`
/// default `"ants from up there"`:
///   cargo test --manifest-path app/Cargo.toml probe_scan_decode -- --ignored --nocapture
#[test]
#[ignore]
fn probe_scan_decode() {
    let _g = config::use_test_config_dir();
    let src = std::env::var_os("SOUL_AUDIO_PLAYER_FOLDER")
        .map_or_else(|| PathBuf::from("E:/audio-library"), PathBuf::from);
    if !src.is_dir() {
        eprintln!("SKIP probe_scan_decode: {} absent", src.display());
        return;
    }
    let needle = std::env::var("SOUL_PROBE_ALBUM")
        .unwrap_or_else(|_| "ants from up there".to_string())
        .to_lowercase();
    let host = PlayerHandle::offline();
    host.set_sources(&[(src, true)]).expect("scan the library");
    let mut s = State::new(host);
    let aref = s
        .library
        .iter()
        .find(|t| {
            t.album
                .as_deref()
                .is_some_and(|a| a.to_lowercase().contains(&needle))
        })
        .and_then(|t| t.album_ref);
    let Some(aref) = aref else {
        eprintln!("probe_scan_decode: no album matches {needle:?}");
        return;
    };
    s.media.wire(std::sync::Arc::new(|| {}));
    s.media.rebind_library(&s.host);
    let Some(model) = s.scan_model(&aref) else {
        eprintln!("probe_scan_decode: scan_model = None for {aref:?}");
        return;
    };
    for it in &model.items {
        let aspect = it
            .dims
            .map_or(1.0, |(w, h)| f32::from(h) / f32::from(w))
            .clamp(0.3, 3.0);
        let want = crate::media::DisplaySize {
            px: (122.0_f32).max(122.0 * aspect),
            scale: 2.0,
        };
        let req = crate::media::MediaRequest::Scan {
            source_uid: aref.source_uid,
            album_uid: aref.album_uid,
            index: it.index,
        };
        let _ = s.media.scan_image(it, aref, want);
        s.media
            .settle_until_warmed(&[req], std::time::Duration::from_secs(30));
        let frame = s.media.scan_image(it, aref, want);
        let (full, err) = match &frame.full {
            Some(img) => {
                let _ = img.wait();
                (true, img.error().is_some())
            }
            None => (false, false),
        };
        eprintln!(
            "scan[{}] role={:?} dims={:?} fmt={:?} size={} name={:?} -> full={full} err={err} placeholder={}",
            it.index,
            it.role,
            it.dims,
            it.format,
            it.size,
            it.name,
            frame.placeholder.is_some()
        );
    }
}

/// DIAGNOSTIC: enumerate EVERY album in the real library and report its scan model, so the
/// Now Playing scans strip can be judged across the whole library at once (does every
/// scan-bearing album resolve, and what is the max scan count, to size the strip cap).
/// `SOUL_AUDIO_PLAYER_FOLDER` default `E:/audio-library`:
///   cargo test --manifest-path app/Cargo.toml probe_all_scans -- --ignored --nocapture
#[test]
#[ignore]
fn probe_all_scans() {
    let _g = config::use_test_config_dir();
    let src = std::env::var_os("SOUL_AUDIO_PLAYER_FOLDER")
        .map_or_else(|| PathBuf::from("E:/audio-library"), PathBuf::from);
    if !src.is_dir() {
        eprintln!("SKIP probe_all_scans: {} absent", src.display());
        return;
    }
    let host = PlayerHandle::offline();
    host.set_sources(&[(src, true)]).expect("scan the library");
    let mut s = State::new(host);
    s.media.wire(std::sync::Arc::new(|| {}));
    s.media.rebind_library(&s.host);
    let mut refs: Vec<soul_player_host::AlbumUidRef> =
        s.library.iter().filter_map(|t| t.album_ref).collect();
    refs.sort_by_key(|a| (a.source_uid, a.album_uid));
    refs.dedup();
    let name_of = |a: &soul_player_host::AlbumUidRef| {
        s.library
            .iter()
            .find(|t| t.album_ref == Some(*a))
            .and_then(|t| t.album.clone())
            .map_or_else(|| "<unknown>".to_string(), |n| n.to_string())
    };
    let (mut with_scans, mut max_items, mut anomalies) = (0usize, 0usize, 0usize);
    let (mut total_scans, mut decoded_ok, mut albums_with_fail) = (0usize, 0usize, 0usize);
    for a in &refs {
        let images = s
            .host
            .album_side_views(*a)
            .iter()
            .filter(|v| v.kind == soul_player_host::SideKind::Image)
            .count();
        match s.scan_model(a) {
            Some(m) => {
                with_scans += 1;
                max_items = max_items.max(m.items.len());
                // DECODE every scan, not merely resolve the model: confirms the image-ordinal
                // index actually resolves to real pixels through core, library-wide (the
                // regression that hid BCNR's lone `Images/cover.png` behind an absolute side
                // index would surface here as a per-album decode failure).
                let mut failed = 0usize;
                for it in &m.items {
                    let aspect = it
                        .dims
                        .map_or(1.0, |(w, h)| f32::from(h) / f32::from(w))
                        .clamp(0.3, 3.0);
                    let want = crate::media::DisplaySize {
                        px: (122.0_f32).max(122.0 * aspect),
                        scale: 2.0,
                    };
                    let req = crate::media::MediaRequest::Scan {
                        source_uid: a.source_uid,
                        album_uid: a.album_uid,
                        index: it.index,
                    };
                    let _ = s.media.scan_image(it, *a, want);
                    s.media
                        .settle_until_warmed(&[req], std::time::Duration::from_secs(8));
                    if s.media.scan_image(it, *a, want).full.is_some() {
                        decoded_ok += 1;
                    } else {
                        failed += 1;
                    }
                    total_scans += 1;
                }
                if failed > 0 {
                    albums_with_fail += 1;
                }
                eprintln!(
                    "{} items={:>3} images={:>3} decoded={:>3}/{:<3}  {}",
                    if failed == 0 { "OK  " } else { "FAIL" },
                    m.items.len(),
                    images,
                    m.items.len() - failed,
                    m.items.len(),
                    name_of(a)
                );
            }
            // An album with extra image sides (beyond the cover) that resolves NO model is a
            // red flag worth eyeballing (the gallery would show nothing for it).
            None if images > 1 => {
                anomalies += 1;
                eprintln!("??   model=None images={:>3}  {}", images, name_of(a));
            }
            None => {}
        }
    }
    eprintln!(
        "=== {} albums | {} with scans | max {} scans/album | {} anomalies | decoded {}/{} scans | {} albums with a decode failure",
        refs.len(),
        with_scans,
        max_items,
        anomalies,
        decoded_ok,
        total_scans,
        albums_with_fail
    );
}

/// Read-only verification against the real on-disk library (Phase 1 Task 8). Scans the
/// real `E:\audio-library` (HOYO-MiX: 52 albums / 2047 tracks) through the real host plus
/// the app's `scan_model` and the unified media cache into THIS thread's throwaway config dir,
/// picks the richest album by scan count (Genshin Symphony (Live)), and asserts: the grid model
/// enumerates the expected image-scan count (`SideKind::Image` only; any Info/Lyrics/Pdf side is
/// excluded; the external Front cover is excluded as a duplicate of the album header), role-
/// ordered, multi-disc; every scan decodes to a real texture or resolves to a placeholder
/// without panicking; and the read-only library is BYTE-FOR-BYTE unchanged, with no `.soulidx`
/// / lock / cache artifact created under it (the scan state lives in the config dir). The cold
/// thumbnail decode wall time is printed, not gated. Mirrors the host crate's
/// `real_library_v9_cold_then_warm` snapshot discipline, one layer up (through `scan_model` +
/// the media cache, the gallery's own path).
///
/// Note: side files are attributed to an album only when the album is a SUBFOLDER of the
/// scanned root (not when the album folder itself is the root), so this points at the
/// library root and selects the album, rather than scanning the bare album folder.
///
/// `#[ignore]` (needs `E:\audio-library`); point it elsewhere with `SOUL_AUDIO_PLAYER_FOLDER` (a
/// library root whose richest album carries the 71-scan Genshin Symphony layout):
///   cargo test --manifest-path app/Cargo.toml real_library_scans_v1 -- --ignored --nocapture
#[test]
#[ignore]
fn real_library_scans_v1() {
    use std::collections::BTreeMap;
    use std::time::{Instant, SystemTime};
    let _g = config::use_test_config_dir();

    let src = std::env::var_os("SOUL_AUDIO_PLAYER_FOLDER")
        .map_or_else(|| PathBuf::from("E:/audio-library"), PathBuf::from);
    if !src.is_dir() {
        eprintln!(
            "SKIP real_library_scans_v1: {} is absent \
                 (set SOUL_AUDIO_PLAYER_FOLDER to a library root to run it)",
            src.display()
        );
        return;
    }

    // A recursive path -> (len, mtime) snapshot of the library tree. Deterministic
    // (`BTreeMap`), so `before == after` is a byte-for-byte unchanged assertion and a
    // created / removed path shows up as a key difference.
    fn snapshot(root: &std::path::Path) -> BTreeMap<PathBuf, (u64, Option<SystemTime>)> {
        let mut out = BTreeMap::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&dir) else {
                continue;
            };
            for e in rd.flatten() {
                let p = e.path();
                let Ok(md) = e.metadata() else { continue };
                if md.is_dir() {
                    stack.push(p);
                } else {
                    out.insert(p, (md.len(), md.modified().ok()));
                }
            }
        }
        out
    }

    let before = snapshot(&src);
    assert!(!before.is_empty(), "the library snapshot is non-empty");
    // The scan state / identity / thumb cache must go to the config dir, never under the
    // read-only library: a `.soulidx` sidecar must never appear beside the music.
    let soulidx = src.join(".soulidx");
    let soulidx_before = soulidx.exists();

    // Scan the library through the real host into this thread's temp config dir (no persister
    // wired, so no scan state is written even there).
    let host = PlayerHandle::offline();
    host.set_sources(&[(src.clone(), true)])
        .expect("scan the library");
    let mut s = State::new(host);

    // The album with the most RAW image side files (the Genshin Symphony (Live) gallery, whose
    // disc-1 scans are byte-identical duplicates of its disc-0 scans). Selecting by the raw
    // on-disk side count (not the de-duplicated model count) reliably targets that duplicate
    // album, so the dedup-collapse assertion below has duplicates to collapse. Collect the
    // distinct album refs first so each is scanned once.
    let mut refs: Vec<soul_player_host::AlbumUidRef> =
        s.library.iter().filter_map(|t| t.album_ref).collect();
    refs.sort_by_key(|a| (a.source_uid, a.album_uid));
    refs.dedup();
    let raw_image_count = |a: &soul_player_host::AlbumUidRef| {
        s.host
            .album_side_views(*a)
            .iter()
            .filter(|v| v.kind == soul_player_host::SideKind::Image)
            .count()
    };
    let album = refs
        .iter()
        .copied()
        .filter(|a| s.scan_model(a).is_some())
        .max_by_key(raw_image_count)
        .expect("at least one album resolves an image-bearing scan model");
    let model = s.scan_model(&album).expect("the album has image scans");

    // (1) The raw gallery lists 71 image side files (the external Front cover is already excluded
    // as the album-header duplicate). On disk EVERY scan exists twice -- a plain name and a byte-
    // identical `Disc 1 - ` prefixed copy -- so the host parses the prefixed set as "disc 1" and
    // trips a FALSE multi-disc of the same pictures. The content de-duplication (Resp-D Fix 1)
    // collapses each byte-identical pair to its lower-disc representative, and the content-aware
    // cover drop removes the `Disc 1 - cover.jpg` copy of the header cover too, so the grid shows
    // each unique scan ONCE, the false second disc is gone, and the model is SINGLE-disc and
    // ~half the raw count. Role-ordered (Front leads). The raw side count is read from the host to
    // prove the collapse (verified on `E:\audio-library`: raw=71, unique=35, jxl=34, multi_disc
    // false).
    let cover = s.host.album_cover_side_index(album);
    let raw_images = s
        .host
        .album_side_views(album)
        .iter()
        .filter(|v| v.kind == soul_player_host::SideKind::Image && Some(v.index) != cover)
        .count();
    let unique = model.items.len();
    assert_eq!(
        raw_images, 71,
        "the raw gallery lists 71 image side files (pre-dedup); got {raw_images}"
    );
    assert_eq!(
        unique, 35,
        "content dedup collapses the byte-identical disc-1 duplicates to 35 unique scans; got {unique}"
    );
    assert!(
        unique < raw_images,
        "the duplicates really collapsed: {unique} unique < {raw_images} raw"
    );
    assert_eq!(
        model.items[0].role,
        soul_player_host::SideRole::Front,
        "the grid leads with the Front cover"
    );
    assert!(
        !model.multi_disc,
        "every disc-1 scan (including the cover copy) was a duplicate, so after dedup the album \
             is single-disc"
    );
    let jxl = model
        .items
        .iter()
        .filter(|i| i.format == Some(soul_player_host::ImageFormat::Jxl))
        .count();
    assert_eq!(jxl, 34, "34 of the unique scans are JPEG XL; got {jxl}");

    // (2) Every scan decodes to a real texture or resolves to a placeholder, no panic. The
    // media pool decodes off the UI thread; schedule every thumb, `settle` until the pool
    // lands them, then re-request (a mem hit) and block on `Image::wait()`. A `Decode::Broken`
    // or decode-failed side yields `None` (the broken placeholder).
    s.media.wire(std::sync::Arc::new(|| {}));
    s.media.rebind_library(&s.host);
    let want = media::DisplaySize {
        px: 176.0,
        scale: 2.0,
    };
    let t = Instant::now();
    for it in &model.items {
        let _ = s.media.scan_image(it, album, want);
    }
    s.media.settle();
    let (mut decoded, mut placeholder, mut errored) = (0usize, 0usize, 0usize);
    for it in &model.items {
        match s.media.scan_image(it, album, want).full {
            Some(img) => {
                let _ = img.wait();
                if img.error().is_some() {
                    errored += 1;
                } else {
                    decoded += 1;
                }
            }
            None => placeholder += 1,
        }
    }
    let elapsed = t.elapsed();
    assert_eq!(
        decoded + placeholder + errored,
        unique,
        "every unique scan resolves to a texture or a placeholder, none panics"
    );
    assert_eq!(errored, 0, "no scan decodes to a texture error");

    // (3) The read-only library is byte-for-byte unchanged; no scan state leaked into it.
    let after = snapshot(&src);
    let changed: Vec<&PathBuf> = after
        .iter()
        .filter(|(p, m)| before.get(*p) != Some(*m))
        .map(|(p, _)| p)
        .collect();
    assert!(
        changed.is_empty(),
        "paths were created or modified under the read-only library: {changed:?}"
    );
    let removed: Vec<&PathBuf> = before.keys().filter(|p| !after.contains_key(*p)).collect();
    assert!(
        removed.is_empty(),
        "paths disappeared from the read-only library: {removed:?}"
    );
    assert_eq!(before, after, "the library is byte-for-byte unchanged");
    assert_eq!(
        soulidx_before,
        soulidx.exists(),
        "a .soulidx scan-state artifact must not appear under the read-only library"
    );
    assert!(
        !soulidx.exists(),
        "scan state lives in the config dir, not under the library"
    );

    eprintln!(
        "PASS real_library_scans_v1: richest album {raw_images} raw scans -> {unique} unique \
             after dedup ({jxl} JXL + {} other), decoded {decoded} / {placeholder} placeholder, \
             multi_disc={}; library byte-for-byte unchanged ({} files scanned); thumb decode wall \
             {elapsed:?}",
        unique - jxl,
        model.multi_disc,
        before.len(),
    );
}

/// An album with no image scans renders no Scans section (the memo returns `None`,
/// so `album_detail` drops in the empty `scans-none` placeholder instead).
#[test]
fn scans_section_is_absent_for_an_album_with_no_image_scans() {
    use rune::{Env, Runtime};
    let _locale = crate::config::use_test_locale("en");

    let host = PlayerHandle::offline();
    let root = e2e_lib_dir("scans_none_render");
    test_fixtures::put(
        &root,
        "Album/01.flac",
        &test_fixtures::flac_with_comments(&["ALBUM=A", "ARTIST=B", "TITLE=T", "TRACKNUMBER=1"]),
    );
    host.set_sources(&[(root, true)]).expect("scan");

    let mut s = State::new(host);
    let album = s
        .library
        .iter()
        .find_map(|t| t.album_ref)
        .expect("the staged album has a durable ref");
    s.open_album = Some(AlbumRef {
        key: 0,
        name: "A".into(),
        album: Some(album),
    });
    s.route = Route::Album;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 1600.0), env);
    rt.frame(0.0);
    rt.frame(0.0);

    assert!(
        !rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("scans-section")),
        "no Scans section renders for an album without scans"
    );
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("scans-none")),
        "the empty placeholder stands in its place"
    );
}

/// A multi-disc album (the Genshin OST layout: tracks + scans under `Disc N - <title>`
/// folders) renders the Scans section split into per-disc captioned groups, in disc
/// order, with each disc's cells under its caption.
#[test]
fn scans_grid_groups_a_multi_disc_album_into_ordered_disc_captions() {
    use rune::{Env, Runtime};
    let _locale = crate::config::use_test_locale("en");

    let host = PlayerHandle::offline();
    let root = e2e_lib_dir("scans_multi_disc");
    // One album folder. A root-level `front.jpg` is a WHOLE-ALBUM scan (disc 0); the rest
    // carry a `Disc N - ` filename prefix, so the indexer reads disc 1 / disc 2 from the
    // name (and the role from the rest). Keeping the tracks single-disc avoids the
    // tracklist's own disc headers muddying the assertion. Embedded cover art keeps the
    // disc-0 `front.jpg` a genuine scan (the gallery drops only a side-file cover).
    test_fixtures::put(
        &root,
        "Album/01.flac",
        &test_fixtures::flac_with_comments_and_art(&[
            "ALBUM=GI",
            "ARTIST=HOYO",
            "TITLE=T1",
            "TRACKNUMBER=1",
        ]),
    );
    // Disc 0: a whole-album scan with no disc prefix (exercises the `disc == 0` caption).
    test_fixtures::put(
        &root,
        "Album/front.jpg",
        &scan_fixture_raster(60, 60, [180, 120, 60], image::ImageFormat::Jpeg),
    );
    // Each disc's scans carry DISTINCT dimensions so the content-dedup keeps them: this is a
    // GENUINE multi-disc album (different pictures per disc), not the duplicate-file case the
    // dedup collapses, and equal-size solid-color rasters would otherwise alias on `(size,
    // dims)` (a local scan computes no content hash).
    test_fixtures::put(
        &root,
        "Album/Disc 1 - front.jpg",
        &scan_fixture_raster(62, 62, [200, 60, 60], image::ImageFormat::Jpeg),
    );
    test_fixtures::put(
        &root,
        "Album/Disc 1 - booklet.png",
        &scan_fixture_raster(40, 56, [60, 200, 60], image::ImageFormat::Png),
    );
    test_fixtures::put(
        &root,
        "Album/Disc 2 - front.jpg",
        &scan_fixture_raster(64, 64, [60, 60, 200], image::ImageFormat::Jpeg),
    );
    test_fixtures::put(
        &root,
        "Album/Disc 2 - back.jpg",
        &scan_fixture_raster(66, 66, [200, 200, 60], image::ImageFormat::Jpeg),
    );
    host.set_sources(&[(root, true)]).expect("scan");

    let mut s = State::new(host);
    let album = s
        .library
        .iter()
        .find_map(|t| t.album_ref)
        .expect("the staged album has a durable ref");

    // The model spans the whole album plus two discs (so the section takes its multi-disc
    // branch), and `group_by_disc` splits it 1 / 2 / 2 across discs 0 / 1 / 2.
    let model = s.scan_model(&album).expect("the album has image scans");
    assert!(
        model.multi_disc,
        "a scan set across two discs is multi-disc"
    );
    assert_eq!(
        model.items.len(),
        5,
        "five image scans: one whole-album plus two per disc"
    );
    let disc_of: std::collections::HashMap<u32, u8> =
        model.items.iter().map(|i| (i.index, i.disc)).collect();
    let groups = crate::scans::group_by_disc(&model);
    assert_eq!(
        groups
            .iter()
            .map(|(d, items)| (*d, items.len()))
            .collect::<Vec<_>>(),
        vec![(0, 1), (1, 2), (2, 2)],
        "group_by_disc splits whole-album (0) then disc 1 then disc 2"
    );

    // Pre-warm the thumbs through the media pool (schedule, `settle`, then block on `wait`).
    s.media.wire(std::sync::Arc::new(|| {}));
    s.media.rebind_library(&s.host);
    let want = media::DisplaySize {
        px: 176.0,
        scale: 2.0,
    };
    for it in &model.items {
        let _ = s.media.scan_image(it, album, want);
    }
    s.media.settle();
    for it in &model.items {
        if let Some(img) = s.media.scan_image(it, album, want).full {
            let _ = img.wait();
        }
    }

    s.open_album = Some(AlbumRef {
        key: 0,
        name: "GI".into(),
        album: Some(album),
    });
    s.route = Route::Album;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    // Tall enough that the tracklist + both disc groups lay out unclipped.
    let mut rt = Runtime::new(s, view, (1100.0, 2000.0), env);
    rt.set_live_waker(std::sync::Arc::new(|| {}));
    rt.frame(0.0);
    rt.frame(0.0);

    assert!(
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("scans-section")),
        "the Scans section renders"
    );

    // Every disc group's caption renders, keyed so it is addressed unambiguously (never
    // confused with the tracklist's own disc headers), each with its EXPECTED text: the
    // whole-album group counts through the plural family ("1 scan"), every real disc names
    // itself ("Disc 1" / "Disc 2"). They stack in disc order (0 above 1 above 2).
    let caption = |disc: u8| {
        let key = format!("scans-disc-{disc}");
        rt.elements()
            .iter()
            .find(|e| e.key.as_deref() == Some(key.as_str()))
            .map(|e| (e.rect[1], e.text.as_deref().unwrap_or("").to_owned()))
    };
    let (d0, t0) = caption(0).expect("the whole-album scans caption renders");
    let (d1, t1) = caption(1).expect("the Disc 1 scans caption renders");
    let (d2, t2) = caption(2).expect("the Disc 2 scans caption renders");
    assert_eq!(
        t0.as_str(),
        crate::plural::tn("album.scans", 1).as_str(),
        "the whole-album caption counts through the plural family"
    );
    assert_eq!(t1.as_str(), "Disc 1", "the disc-1 caption names its disc");
    assert_eq!(t2.as_str(), "Disc 2", "the disc-2 caption names its disc");
    assert!(
        d0 < d1 && d1 < d2,
        "captions stack in disc order (d0={d0}, d1={d1}, d2={d2})"
    );

    // Each disc's cells sit under its own caption and above the next group: the whole-album
    // cell between captions 0 and 1, disc-1 cells between 1 and 2, disc-2 cells below 2.
    // That is exactly `group_by_disc`'s split, rendered as separate flows.
    let cells: Vec<(f32, u8)> = rt
        .elements()
        .iter()
        .filter_map(|e| {
            let idx: u32 = e.key.as_deref()?.strip_prefix("scan-")?.parse().ok()?;
            Some((e.rect[1], disc_of[&idx]))
        })
        .collect();
    assert_eq!(cells.len(), 5, "every scan drew a cell");
    for (y, disc) in &cells {
        match disc {
            0 => assert!(
                *y > d0 && *y < d1,
                "the whole-album cell sits under caption 0 (y={y}, d0={d0}, d1={d1})"
            ),
            1 => assert!(
                *y > d1 && *y < d2,
                "a disc-1 cell sits under the Disc 1 caption (y={y}, d1={d1}, d2={d2})"
            ),
            2 => assert!(
                *y > d2,
                "a disc-2 cell sits under the Disc 2 caption (y={y}, d2={d2})"
            ),
            _ => unreachable!("the fixture only has discs 0, 1 and 2"),
        }
    }
}

/// The scans grid REFLOWS: rendered at a narrow (but still desktop) window it packs
/// FEWER cells per row than at a wide one. Both widths render the SAME grid on the SAME
/// album page (not two different pages), so the column delta is the virtualized grid's
/// own column chunking (`grid::columns` -> `flatten_rows`), counted from the cells that
/// share the top row's y.
#[test]
fn scans_grid_reflows_to_fewer_columns_at_a_narrower_width() {
    use rune::{Env, Runtime};
    let _locale = crate::config::use_test_locale("en");

    let host = PlayerHandle::offline();
    let root = e2e_lib_dir("scans_reflow");
    test_fixtures::put(
        &root,
        "Album/01.flac",
        // Embedded cover art, so `front.jpg` is a genuine scan (nothing dropped).
        &test_fixtures::flac_with_comments_and_art(&[
            "ALBUM=A",
            "ARTIST=B",
            "TITLE=T",
            "TRACKNUMBER=1",
        ]),
    );
    // Enough scans that even the wide row is full (so the count is the column count, not
    // just the scan count): a front, a back, and ten booklets = twelve single-disc scans.
    test_fixtures::put(
        &root,
        "Album/front.jpg",
        &scan_fixture_raster(60, 60, [200, 60, 60], image::ImageFormat::Jpeg),
    );
    test_fixtures::put(
        &root,
        "Album/back.jpg",
        &scan_fixture_raster(62, 62, [60, 60, 200], image::ImageFormat::Jpeg),
    );
    // Each booklet gets a DISTINCT height so the content-dedup keeps all ten: byte-identical
    // PNGs (same dims + color) collapse to one, which would leave too few cells to reflow. The
    // small height spread does not change the fixed grid column width, only each cell's aspect.
    for i in 1..=10u32 {
        test_fixtures::put(
            &root,
            &format!("Album/booklet ({i}).png"),
            &scan_fixture_raster(160 + i, 160, [60, 200, 60], image::ImageFormat::Png),
        );
    }
    host.set_sources(&[(root, true)]).expect("scan");

    // The cells sharing the top row's y, at one desktop window width.
    let top_row_cells = |window_w: f32| -> usize {
        let mut s = State::new(host.clone());
        let album = s
            .library
            .iter()
            .find_map(|t| t.album_ref)
            .expect("the staged album has a durable ref");
        assert!(
            !s.scan_model(&album)
                .expect("the album has image scans")
                .multi_disc,
            "the reflow fixture is single-disc (one flow, no per-disc split)"
        );
        s.media.wire(std::sync::Arc::new(|| {}));
        s.open_album = Some(AlbumRef {
            key: 0,
            name: "A".into(),
            album: Some(album),
        });
        s.route = Route::Album;
        let env = Env {
            system_dark: true,
            scale: 2.0,
        };
        let mut rt = Runtime::new(s, view, (window_w, 1600.0), env);
        rt.set_live_waker(std::sync::Arc::new(|| {}));
        rt.frame(0.0);
        rt.frame(0.0); // the second frame reads back the measured content-pane width
        let rects: Vec<[f32; 4]> = rt
            .elements()
            .iter()
            .filter_map(|e| {
                e.key
                    .as_deref()?
                    .strip_prefix("scan-")?
                    .parse::<u32>()
                    .ok()?;
                Some(e.rect)
            })
            .collect();
        assert!(!rects.is_empty(), "the grid drew cells at width {window_w}");
        let top = rects.iter().map(|r| r[1]).fold(f32::INFINITY, f32::min);
        rects.iter().filter(|r| (r[1] - top).abs() < 1.0).count()
    };

    // Both widths stay above MOBILE_BREAKPOINT (640), so each renders the desktop grid,
    // not the mobile nav menu: a true like-for-like reflow comparison.
    let wide = top_row_cells(1600.0);
    let narrow = top_row_cells(700.0);
    assert!(
        wide >= 2,
        "a wide window packs several columns (got {wide})"
    );
    assert!(
        narrow >= 1,
        "a narrow window still packs at least one (got {narrow})"
    );
    assert!(
        narrow < wide,
        "the grid reflows to FEWER columns as it narrows (wide={wide}, narrow={narrow})"
    );
}

/// A tall scan set (28 scans, more than any one screenful) at a SHORT window for the
/// album detail page. Resp-E's TDD proof: the Scans grid is now ONE virtualized
/// `El::virtual_rows` list (`views::scans::section`), so the FIRST paint builds only the
/// on-screen window of cells -- and so schedules a decode (`State::media::scan_image`,
/// called once per built [`crate::views::scans::cell`]) for only those -- not every one
/// of the 28 scans unconditionally. Scrolling down then builds cells that were not
/// mounted a moment ago (the hard "scrolling reveals the rest" constraint); the media
/// pool itself is untouched (that is a separate task), only WHICH cells ask it to decode.
#[test]
fn scans_grid_virtualizes_builds_only_the_visible_window_and_more_on_scroll() {
    use rune::{Env, Runtime};
    let _locale = crate::config::use_test_locale("en");

    let host = PlayerHandle::offline();
    let root = e2e_lib_dir("scans_virtualize");
    test_fixtures::put(
        &root,
        "Album/01.flac",
        &test_fixtures::flac_with_comments_and_art(&[
            "ALBUM=A",
            "ARTIST=B",
            "TITLE=T",
            "TRACKNUMBER=1",
        ]),
    );
    // 28 single-disc scans, each a DISTINCT height so the content-dedup (keyed on
    // `(size, dims)` for a local scan with no content hash) keeps every one: more than
    // any single screenful can show at once.
    const N: u32 = 28;
    for i in 1..=N {
        test_fixtures::put(
            &root,
            &format!("Album/booklet ({i}).png"),
            &scan_fixture_raster(160 + i, 160, [60, 200, 60], image::ImageFormat::Png),
        );
    }
    host.set_sources(&[(root, true)]).expect("scan");

    let mut s = State::new(host);
    let album = s
        .library
        .iter()
        .find_map(|t| t.album_ref)
        .expect("the staged album has a durable ref");
    let model = s.scan_model(&album).expect("the album has image scans");
    assert_eq!(
        model.items.len(),
        N as usize,
        "every distinct-height scan survives the content dedup"
    );
    assert!(!model.multi_disc, "a single folder of scans is single-disc");
    s.media.wire(std::sync::Arc::new(|| {}));
    s.open_album = Some(AlbumRef {
        key: 0,
        name: "A".into(),
        album: Some(album),
    });
    s.route = Route::Album;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };

    fn scan_cells(rt: &Runtime<State>) -> std::collections::HashSet<u32> {
        rt.elements()
            .iter()
            .filter_map(|e| e.key.as_deref()?.strip_prefix("scan-")?.parse().ok())
            .collect()
    }

    // A SHORT window: the hero + one track + the grid overflow it, so the grid's own
    // virtualized viewport only covers a few rows.
    let mut rt = Runtime::new(s, view, (900.0, 220.0), env);
    rt.set_live_waker(std::sync::Arc::new(|| {}));
    rt.frame(0.0);
    rt.frame(0.0); // the second frame reads back the measured content-pane width

    let built_first_paint = scan_cells(&rt);
    assert!(
        !built_first_paint.is_empty(),
        "at least the first row builds (non-vacuous)"
    );
    assert!(
        built_first_paint.len() < N as usize,
        "first paint builds only the on-screen window, not every one of the {N} scans \
             (built {})",
        built_first_paint.len()
    );
    assert!(
        built_first_paint.len() <= 12,
        "the window is a handful of rows, not a large fraction of the 28-scan grid \
             (built {})",
        built_first_paint.len()
    );

    // Scrolling down builds cells that were not there a moment ago.
    rt.update(|_s: &mut State, tx: &mut Tx| tx.scroll_to_y("album-detail-content", 4000.0));
    rt.settle_all();
    rt.frame(0.0);
    rt.frame(0.0);
    let built_after_scroll = scan_cells(&rt);
    assert!(
        built_after_scroll
            .iter()
            .any(|idx| !built_first_paint.contains(idx)),
        "scrolling down builds scans that were off-screen a moment ago (first paint \
             {built_first_paint:?}, after scroll {built_after_scroll:?})"
    );
}

/// Resp-E's second TDD proof: a cell the virtualized grid only built AFTER scrolling to
/// it still opens the fullscreen viewer at its correct ABSOLUTE position in the
/// role-ordered `ScanModel::items` (the viewer's own index space), not a row-local or
/// chunk-relative index. Guards the exact bug a naive `positions.chunks(cols)` rewrite
/// could introduce: handing [`crate::views::scans::cell`] an index relative to its row or
/// chunk instead of the scan's true position in the model.
#[test]
fn scans_grid_virtualized_cell_opens_the_viewer_at_its_absolute_model_position() {
    use rune::{Env, Runtime};
    let _locale = crate::config::use_test_locale("en");

    let host = PlayerHandle::offline();
    let root = e2e_lib_dir("scans_virtualize_viewer_index");
    test_fixtures::put(
        &root,
        "Album/01.flac",
        &test_fixtures::flac_with_comments_and_art(&[
            "ALBUM=A",
            "ARTIST=B",
            "TITLE=T",
            "TRACKNUMBER=1",
        ]),
    );
    const N: u32 = 28;
    for i in 1..=N {
        test_fixtures::put(
            &root,
            &format!("Album/booklet ({i}).png"),
            &scan_fixture_raster(160 + i, 160, [60, 200, 60], image::ImageFormat::Png),
        );
    }
    host.set_sources(&[(root, true)]).expect("scan");

    let mut s = State::new(host);
    let album = s
        .library
        .iter()
        .find_map(|t| t.album_ref)
        .expect("the staged album has a durable ref");
    let model = s.scan_model(&album).expect("the album has image scans");
    s.media.wire(std::sync::Arc::new(|| {}));
    s.open_album = Some(AlbumRef {
        key: 0,
        name: "A".into(),
        album: Some(album),
    });
    s.route = Route::Album;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (900.0, 500.0), env);
    rt.set_live_waker(std::sync::Arc::new(|| {}));
    rt.frame(0.0);
    rt.frame(0.0);

    fn mounted_scan_indices(rt: &Runtime<State>) -> std::collections::HashSet<u32> {
        rt.elements()
            .iter()
            .filter_map(|e| e.key.as_deref()?.strip_prefix("scan-")?.parse().ok())
            .collect()
    }
    let before = mounted_scan_indices(&rt);

    rt.update(|_s: &mut State, tx: &mut Tx| tx.scroll_to_y("album-detail-content", 4000.0));
    rt.settle_all();
    rt.frame(0.0);
    rt.frame(0.0);

    // Among the scans newly built by the scroll, click the one that is FULLY on-screen
    // (its clipped `visible` rect, not the raw layout rect, which can extend past the
    // viewport for a row only PARTIALLY revealed at the overscan edge -- clicking that
    // row's unclipped center would miss the actual hit area and is not what a real
    // pointer click could ever do).
    let target = rt
        .elements()
        .into_iter()
        .filter_map(|e| {
            let idx: u32 = e.key.as_deref()?.strip_prefix("scan-")?.parse().ok()?;
            (!before.contains(&idx) && (e.visible[3] - e.rect[3]).abs() < 0.5)
                .then_some((idx, e.visible))
        })
        .next()
        .expect("scrolling revealed at least one FULLY on-screen scan that was not built before");
    let (newly_visible, visible_rect) = target;

    let expected_cur = model
        .items
        .iter()
        .position(|it| it.index == newly_visible)
        .expect("the clicked scan is one of the model's items");

    let (x, y) = (
        visible_rect[0] + visible_rect[2] * 0.5,
        visible_rect[1] + visible_rect[3] * 0.5,
    );
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert_eq!(
        rt.state.scans_viewer.map(|v| v.cur),
        Some(expected_cur),
        "a virtualized cell (built only after scrolling to it) still opens the viewer at \
             its ABSOLUTE position in the role-ordered model ({expected_cur} for scan index \
             {newly_visible}), not a row-local or chunk-relative index"
    );
}

/// Build a track with (or without) a loudness reading `(dr, integrated_lufs)`, for the
/// client-side loudness-sort tests.
fn tv_loud(id: u32, metrics: Option<(f32, f32)>) -> soul_player_host::TrackView {
    soul_player_host::TrackView {
        id,
        title: Some(format!("T{id}")),
        artist: Some("A".into()),
        album: Some("Alb".into()),
        genre: Some("Rock".into()),
        duration_secs: 1.0,
        remote_source: None,
        original_date: 0,
        release_date: 0,
        loudness: metrics.map(|(dr, integrated_lufs)| TrackLoudness {
            integrated_lufs,
            lra: 5.0,
            true_peak_dbtp: -1.0,
            plr: 8.0,
            dr,
        }),
        format: None,
        album_key: crate::views::albums::test_album_key(Some("Alb")),
        ..Default::default()
    }
}

/// The client-side DR sort orders analyzed tracks by descending DR (most dynamic
/// first) and keeps un-analyzed tracks in their original order at the end.
#[test]
fn sort_by_loudness_orders_dr_desc_with_unanalyzed_last() {
    let mut lib = vec![
        tv_loud(1, Some((6.0, -14.0))),
        tv_loud(2, None),
        tv_loud(3, Some((14.0, -14.0))),
        tv_loud(4, Some((10.0, -14.0))),
        tv_loud(5, None),
    ];
    sort_by_loudness(&mut lib, LoudnessKey::Dr);
    let ids: Vec<u32> = lib.iter().map(|t| t.id).collect();
    assert_eq!(
        ids,
        vec![3, 4, 1, 2, 5],
        "analyzed by descending DR, then un-analyzed in original order"
    );
}

/// The Loudness sort keys on Integrated LUFS, loudest (highest value, closest to 0)
/// first; un-analyzed last.
#[test]
fn sort_by_loudness_orders_lufs_desc_with_unanalyzed_last() {
    let mut lib = vec![
        tv_loud(1, Some((10.0, -20.0))),
        tv_loud(2, Some((10.0, -9.0))),
        tv_loud(3, None),
        tv_loud(4, Some((10.0, -14.0))),
    ];
    sort_by_loudness(&mut lib, LoudnessKey::Loudness);
    let ids: Vec<u32> = lib.iter().map(|t| t.id).collect();
    assert_eq!(ids, vec![2, 4, 1, 3], "loudest first, un-analyzed last");
}

/// Picking a loudness sort records it (so the pill lights and the next tick re-applies
/// it); picking a baked axis sort then clears it.
#[test]
fn loudness_and_axis_sorts_are_mutually_exclusive() {
    let host = PlayerHandle::offline();
    host.open_folder(&testdata_dir()).expect("scan testdata");
    let mut s = State::new(host);
    assert_eq!(s.loudness_sort, None, "no loudness sort by default");

    set_loudness_sort(&mut s, LoudnessKey::Dr);
    assert_eq!(
        s.loudness_sort,
        Some(LoudnessKey::Dr),
        "the loudness sort is recorded"
    );

    set_sort(&mut s, BrowseAxis::Title);
    assert_eq!(
        s.loudness_sort, None,
        "an axis sort clears the loudness sort"
    );
    assert_eq!(s.sort_axis, BrowseAxis::Title);
}

/// A library refresh that does NOT go through the sort setters (the filesystem
/// watcher / Sources edits via `apply_watch`, and the remote connect/disconnect
/// paths) must still honor the user's ACTIVE sort. Otherwise the Tracks list
/// silently reverts to default (Artist-Album-Track) order while the sort pill
/// stays lit. Here a DR loudness sort is active and a rescan delivers views in
/// default order; the folded-in library must come back DR-sorted.
#[test]
fn a_refresh_keeps_the_active_loudness_sort() {
    let host = PlayerHandle::offline();
    host.open_folder(&testdata_dir()).expect("scan testdata");
    let mut s = State::new(host);
    set_loudness_sort(&mut s, LoudnessKey::Dr);

    // A rescan (watcher / Sources edit) hands back fresh views in DEFAULT order,
    // with mixed DR values and one un-analyzed track.
    apply_watch(
        &mut s,
        WatchUpdate {
            views: vec![
                tv_loud(1, Some((5.0, -10.0))),
                tv_loud(2, Some((12.0, -9.0))),
                tv_loud(3, None),
                tv_loud(4, Some((9.0, -14.0))),
            ],
            sources: Vec::new(),
            remap: None,
        },
    );

    let ids: Vec<u32> = s.library.iter().map(|t| t.id).collect();
    assert_eq!(
        ids,
        vec![2, 4, 1, 3],
        "DR-descending (un-analyzed last) kept after the refresh, not reverted to default"
    );
}

/// Same invariant for a baked-axis sort: after a refresh the library is re-fetched
/// in the active axis, not left in the default order the refresh arrived in.
#[test]
fn a_refresh_keeps_the_active_axis_sort() {
    let host = PlayerHandle::offline();
    host.open_folder(&testdata_dir()).expect("scan testdata");
    let mut s = State::new(host);
    set_sort(&mut s, BrowseAxis::Title);
    let want: Vec<u32> = s
        .host
        .views_by(BrowseAxis::Title)
        .iter()
        .map(|t| t.id)
        .collect();

    // A rescan hands back default-order views (synthetic ids, discarded by the
    // axis re-fetch the refresh must perform).
    apply_watch(
        &mut s,
        WatchUpdate {
            views: vec![tv_loud(1, None), tv_loud(2, None)],
            sources: Vec::new(),
            remap: None,
        },
    );

    let got: Vec<u32> = s.library.iter().map(|t| t.id).collect();
    assert_eq!(
        got, want,
        "re-fetched in Title order, not left in the default-order WatchUpdate"
    );
}

/// A populated library shows the search bar, and a matching query keeps the
/// matching track visible.
#[test]
fn search_keeps_matching_tracks_and_shows_the_bar() {
    let host = PlayerHandle::offline();
    host.open_folder(&testdata_dir()).expect("scan testdata");
    let mut s = State::new(host);
    assert!(!s.library.is_empty());
    let first = s.library[0].clone();
    let needle = first
        .title
        .clone()
        .or_else(|| first.artist.as_deref().map(str::to_string))
        .expect("first track has a title or artist to search for");
    s.library_search = rune::TextEdit::new(&needle);
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(
        rt.find("tracks-search-bar").is_some(),
        "the search bar renders"
    );
    assert!(
        rt.find(&format!("track-{}", first.id)).is_some(),
        "the matching track stays visible"
    );
}

/// A query matching nothing filters every row out and shows the empty hint.
#[test]
fn search_with_no_matches_hides_rows() {
    let host = PlayerHandle::offline();
    host.open_folder(&testdata_dir()).expect("scan testdata");
    let mut s = State::new(host);
    let first_id = s.library[0].id;
    s.library_search = rune::TextEdit::new("zzz-no-such-track-zzz");
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(
        rt.find("no-matches").is_some(),
        "a non-matching query shows the empty message"
    );
    assert!(
        rt.find(&format!("track-{first_id}")).is_none(),
        "non-matching rows are filtered out"
    );
}

/// Each track row carries the Spotify-style ⋯ "more" button (keyed
/// `track-more-{id}`, revealed on hover) that opens the shared context menu, and
/// no longer the old inline `+` enqueue button. The menu's own actions are
/// unit-tested in `views::track_row::tests`.
#[test]
fn track_rows_offer_the_more_menu_button() {
    let host = PlayerHandle::offline();
    host.open_folder(&testdata_dir()).expect("scan testdata");
    let s = State::new(host);
    let first_id = s.library[0].id;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(
        rt.find(&format!("track-more-{first_id}")).is_some(),
        "a track row offers the ⋯ more-options button"
    );
    assert!(
        rt.find(&format!("enqueue-{first_id}")).is_none(),
        "the old inline + enqueue button is gone"
    );
}

/// A fully-populated single-track library over a recording host, with the themed track
/// menu already open for that track (bypassing the hover-revealed ⋯ button's opacity so
/// the test drives the menu, not the reveal). `remote` toggles the file-ops group.
fn track_menu_open(remote: bool) -> Runtime<State> {
    let mut s = State::new(PlayerHandle::recording());
    s.sidebar_collapsed = false;
    s.library = vec![soul_player_host::TrackView {
        id: 7,
        title: Some("Aria".into()),
        artist: Some("Composer".into()),
        album: Some("Amp".into()),
        duration_secs: 60.0,
        remote_source: remote.then(|| "listen.home.lan".to_string()),
        ..Default::default()
    }];
    // Context menus are normally opened WHILE something is playing; mark non-idle so the queue
    // ops don't trigger the from-idle auto-start (that path has its own test).
    s.now_playing_id = Some(7);
    views::track_menu::open_track_menu(
        &mut s,
        views::track_menu::TrackMenu {
            anchor: views::track_menu::MenuAnchor::At(100.0, 100.0),
            target: views::track_menu::MenuTarget::Track {
                id: 7,
                ids: std::rc::Rc::from([7u32]),
                start: 0,
                remote,
                artist: Some("Composer".into()),
                album: Some(AlbumRef::by_name("Amp")),
                album_hidden: None,
            },
        },
    );
    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    rt
}

/// The open themed menu renders its panel and its icon+label rows (replacing the native
/// OS popup, which showed no icons off macOS and did not exist on Linux).
#[test]
fn the_track_menu_renders_its_rows() {
    let rt = track_menu_open(false);
    assert!(rt.find("track-menu").is_some(), "the panel renders");
    for id in [
        "track-menu-play",
        "track-menu-play-next",
        "track-menu-enqueue",
        "track-menu-add-to-playlist",
        "track-menu-go-to-artist",
        "track-menu-go-to-album",
        "track-menu-open-folder",
    ] {
        assert!(rt.find(id).is_some(), "{id} renders");
    }
}

/// A remote track's menu hides the file-ops group (no local file to reveal).
#[test]
fn the_track_menu_hides_open_folder_for_a_remote_track() {
    let rt = track_menu_open(true);
    assert!(rt.find("track-menu").is_some(), "the menu still opens");
    assert!(
        rt.find("track-menu-open-folder").is_none(),
        "a remote track has no containing folder to reveal"
    );
    assert!(
        rt.find("track-menu-enqueue").is_some(),
        "the non-file actions remain"
    );
}

/// The menu is light-dismiss: Escape closes it (via `handle_key`, which a bare test
/// `Runtime` does not auto-wire, so the test sets it like the other key-path tests).
#[test]
fn the_track_menu_closes_on_escape() {
    let mut rt = track_menu_open(false);
    rt.on_key = Some(handle_key);
    assert!(rt.find("track-menu").is_some());
    key(&mut rt, Key::Escape);
    rt.frame(0.0);
    assert!(rt.find("track-menu").is_none(), "Escape dismisses the menu");
}

/// Open the menu for the local track (id 7) and click one item; EVERY pick must close
/// the menu, so that is asserted here and each per-item test only checks the side effect.
fn track_menu_pick(item: &str) -> Runtime<State> {
    let mut rt = track_menu_open(false);
    click_key(&mut rt, item);
    rt.frame(0.0);
    assert!(
        rt.find("track-menu").is_none(),
        "picking {item} closes the menu"
    );
    rt
}

/// Play plays the row's context from the clicked track.
#[test]
fn track_menu_play_plays_the_context() {
    let rt = track_menu_pick("track-menu-play");
    assert_eq!(
        rt.state.host.recorded_commands().last(),
        Some(&Command::PlayContext {
            ids: vec![7],
            start: 0,
        }),
    );
}

/// Play next queues the track to play after the current one.
#[test]
fn track_menu_play_next_sends_play_next() {
    let rt = track_menu_pick("track-menu-play-next");
    assert_eq!(
        rt.state.host.recorded_commands().last(),
        Some(&Command::PlayNext(7)),
    );
}

/// Add to queue appends the track to the override queue.
#[test]
fn track_menu_add_to_queue_sends_enqueue() {
    let rt = track_menu_pick("track-menu-enqueue");
    assert_eq!(
        rt.state.host.recorded_commands().last(),
        Some(&Command::Enqueue(7)),
    );
}

/// Add to playlist opens the themed membership overlay for that track.
#[test]
fn track_menu_add_to_playlist_opens_the_overlay() {
    let rt = track_menu_pick("track-menu-add-to-playlist");
    assert_eq!(
        rt.state.add_to_playlist_for,
        vec![7],
        "the add-to-playlist overlay targets the clicked track"
    );
}

/// Go to artist navigates to that artist's detail page.
#[test]
fn track_menu_go_to_artist_navigates() {
    let rt = track_menu_pick("track-menu-go-to-artist");
    assert!(matches!(rt.state.route, Route::Artist));
    assert_eq!(rt.state.open_artist.as_deref(), Some("Composer"));
}

/// Go to album navigates to that album's detail page.
#[test]
fn track_menu_go_to_album_navigates() {
    let rt = track_menu_pick("track-menu-go-to-album");
    assert!(matches!(rt.state.route, Route::Album));
    assert_eq!(
        rt.state.open_album.as_ref().map(|a| a.name.as_str()),
        Some("Amp"),
    );
}

/// Open containing folder is wired and closes the menu. The folder reveal is a
/// fire-and-forget `open::that` (not a host command, and this headless handle resolves
/// no local path), so there is nothing to record: the item exists, the pick closes, and
/// no spurious host command is sent. The path resolution itself is unit-tested in
/// `views::track_menu` (`containing_folder_is_the_parent_of_a_local_file`).
#[test]
fn track_menu_open_folder_is_wired_and_closes() {
    let rt = track_menu_pick("track-menu-open-folder");
    assert!(
        rt.state.host.recorded_commands().is_empty(),
        "revealing a folder sends no host command"
    );
}

/// The Tracks page (recording host) with the menu open for the FIRST row, anchored far
/// right so the panel does not cover the rows on the left.
fn tracks_with_menu_on_first_row() -> (Runtime<State>, u32, u32) {
    let host = PlayerHandle::recording();
    host.open_folder(&testdata_dir()).expect("scan testdata");
    let s = State::new(host);
    let (id1, id2) = (s.library[0].id, s.library[1].id);
    let mut rt = Runtime::new(
        s,
        view,
        (1400.0, 900.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    let ids: std::rc::Rc<[u32]> = std::rc::Rc::from([id1, id2]);
    rt.update(move |st: &mut State, _tx| {
        views::track_menu::open_track_menu(
            st,
            views::track_menu::TrackMenu {
                anchor: views::track_menu::MenuAnchor::At(1200.0, 500.0),
                target: views::track_menu::MenuTarget::Track {
                    id: id1,
                    ids,
                    start: 0,
                    remote: false,
                    artist: None,
                    album: None,
                    album_hidden: None,
                },
            },
        );
    });
    rt.frame(0.0);
    (rt, id1, id2)
}

/// Close-AND-propagate: left-clicking a track closes the open menu (the panel's `on_any_press`
/// observes the outside press) AND plays the row in the one click, because `on_any_press` does
/// not consume the press, so it still reaches the row. This is the whole point of the feature.
#[test]
fn left_click_a_track_plays_and_closes_the_open_menu() {
    let (mut rt, _id1, id2) = tracks_with_menu_on_first_row();
    click_key(&mut rt, &format!("track-{id2}"));
    assert!(rt.state.track_menu.is_none(), "the menu closes");
    assert!(
        matches!(
            rt.state.host.recorded_commands().last(),
            Some(Command::PlayContext { .. })
        ),
        "and the clicked track plays"
    );
}

/// Right-clicking another track switches the menu to it (closes the first, opens the
/// second) in one gesture.
#[test]
fn right_click_another_track_switches_the_menu() {
    let (mut rt, id1, id2) = tracks_with_menu_on_first_row();
    assert_eq!(
        rt.state
            .track_menu
            .as_ref()
            .and_then(|m| m.target.track_id()),
        Some(id1)
    );
    let (x, y) = rt.find(&format!("track-{id2}")).expect("row 2 renders");
    rt.pointer_move(x, y);
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(0.0);
    assert_eq!(
        rt.state
            .track_menu
            .as_ref()
            .and_then(|m| m.target.track_id()),
        Some(id2),
        "the menu moves to the right-clicked track"
    );
}

/// The context menu is the SAME size whichever way it is opened. The ⋯ button lives inside
/// the content pane (drawn at `ui_zoom`), while a right-click anchors to a window-root point
/// (window scale): without `anchored_unscaled` the ⋯-opened menu inflated by the zoom, so the
/// two triggers produced two different sizes. Reproduce a zoomed pane, open both ways, and
/// assert the panel rect matches.
#[test]
fn the_context_menu_is_window_scaled_from_either_trigger() {
    let (mut rt, id1, _id2) = tracks_with_menu_on_first_row();
    rt.state.ui_zoom = 1.6;
    rt.frame(0.0);
    let menu_size = |rt: &Runtime<State>| {
        // `presented` returns `[x, y, w, h]`.
        let r = rt.presented("track-menu").expect("menu panel renders").0;
        (r[2], r[3])
    };

    // The helper opened it by right-click (the `At` window-root anchor).
    let right_click = menu_size(&rt);

    // Switch the SAME open menu to the ⋯ button's `Below` anchor (inside the zoomed pane).
    rt.state.track_menu.as_mut().expect("menu open").anchor =
        views::track_menu::MenuAnchor::Below(format!("track-more-{id1}"));
    rt.frame(0.0);
    let from_dots = menu_size(&rt);

    assert!(
        (right_click.0 - from_dots.0).abs() < 1.0 && (right_click.1 - from_dots.1).abs() < 1.0,
        "the ⋯ menu {from_dots:?} must be the same size as the right-click menu {right_click:?} \
         (both window-scaled, not inflated by ui_zoom)"
    );
}

/// An album menu's Play / Play next / Add to queue act on EVERY album track: Play starts the
/// whole context, Play next queues them in order (so `PlayNext` is sent in reverse, since it
/// inserts at the front), and Add to queue appends them in order.
#[test]
fn album_menu_playback_acts_on_every_album_track() {
    use crate::views::track_menu::{MenuAnchor, MenuTarget, TrackMenu, open_track_menu};
    let open = || {
        let mut s = State::new(PlayerHandle::recording());
        // Non-idle so the queue ops don't trigger the from-idle auto-start (tested separately).
        s.now_playing_id = Some(10);
        open_track_menu(
            &mut s,
            TrackMenu {
                anchor: MenuAnchor::At(100.0, 100.0),
                target: MenuTarget::Album {
                    ids: std::rc::Rc::from([10u32, 20, 30]),
                    artist: Some("Composer".into()),
                    remote: false,
                    identity: crate::covers::AlbumIdentity::new("Amp".into()),
                },
            },
        );
        let mut rt = Runtime::new(
            s,
            view,
            (1100.0, 720.0),
            Env {
                system_dark: true,
                scale: 2.0,
            },
        );
        rt.frame(0.0);
        rt
    };

    let mut rt = open();
    click_key(&mut rt, "track-menu-play");
    assert!(
        matches!(
            rt.state.host.recorded_commands().as_slice(),
            [Command::ClearQueue, Command::PlayContext { ids, start: 0 }]
                if ids.as_slice() == [10, 20, 30]
        ),
        "Play starts the whole album from the top"
    );

    let mut rt = open();
    click_key(&mut rt, "track-menu-play-next");
    assert_eq!(
        rt.state.host.recorded_commands(),
        vec![
            Command::PlayNext(30),
            Command::PlayNext(20),
            Command::PlayNext(10),
        ],
        "Play next queues every track, reversed so they land in album order"
    );

    let mut rt = open();
    click_key(&mut rt, "track-menu-enqueue");
    assert_eq!(
        rt.state.host.recorded_commands(),
        vec![
            Command::Enqueue(10),
            Command::Enqueue(20),
            Command::Enqueue(30),
        ],
        "Add to queue appends every track in order"
    );
}

/// Clicking a control in the sidebar (the play/pause button) while the menu is open must
/// dismiss it too: `on_any_press` observes the outside press wherever it lands.
#[test]
fn clicking_the_sidebar_play_button_closes_the_menu() {
    let (mut rt, _id1, _id2) = tracks_with_menu_on_first_row();
    assert!(rt.find("track-menu").is_some(), "menu open");
    let (px, py) = rt.find("play-pause").expect("sidebar play button renders");
    rt.pointer_move(px, py);
    rt.pointer_down(px, py);
    rt.pointer_up(px, py);
    rt.frame(0.0);
    assert!(
        rt.state.track_menu.is_none(),
        "clicking the sidebar play button dismisses the open menu"
    );
}

/// A press on empty content (below the rows) dismisses the menu: the panel's `on_any_press`
/// sees the outside press and closes, without consuming it.
#[test]
fn a_press_in_empty_content_closes_the_menu() {
    let (mut rt, _id1, _id2) = tracks_with_menu_on_first_row();
    assert!(rt.find("track-menu").is_some());
    rt.pointer_move(700.0, 760.0);
    rt.pointer_down(700.0, 760.0);
    rt.pointer_up(700.0, 760.0);
    rt.frame(0.0);
    assert!(
        rt.find("track-menu").is_none(),
        "a press on empty content dismisses the menu"
    );
}

/// Track rows show a 32 pt cover thumbnail hugging the title, the old app's
/// `w-8 h-8 rounded-lg` TrackList cover column (ours previously had none).
#[test]
fn track_rows_show_a_32pt_cover_thumbnail() {
    let host = PlayerHandle::offline();
    host.open_folder(&testdata_dir()).expect("scan testdata");
    let s = State::new(host);
    let first_id = s.library[0].id;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    let ([_, _, w, h], _) = rt
        .presented(&format!("track-cover-{first_id}"))
        .expect("the track row renders a cover thumbnail");
    assert!(
        (w - 32.0).abs() <= 0.5 && (h - 32.0).abs() <= 0.5,
        "the cover is 32x32 pt (old app's w-8 h-8), got {w}x{h}"
    );
}

/// A track row for a track carrying a remote source (`TrackView::remote_source
/// == Some(host)`, the per-track Local/Remote marker) shows the subtle cloud
/// badge, whose hover tooltip ([`El::help`]) names that host; a local one
/// (`remote_source == None`, the unremarked default) shows none.
#[test]
fn a_remote_track_row_shows_the_remote_badge_a_local_one_does_not() {
    let _locale = config::use_test_locale("en");
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    s.library = vec![
        soul_player_host::TrackView {
            id: 1,
            title: Some("Streamed".into()),
            artist: Some("A".into()),
            album: Some("Alb".into()),
            genre: Some("Rock".into()),
            duration_secs: 1.0,
            remote_source: Some("listen.home.lan".into()),
            original_date: 0,
            release_date: 0,
            loudness: None,
            format: None,
            album_key: crate::views::albums::test_album_key(Some("Alb")),
            ..Default::default()
        },
        soul_player_host::TrackView {
            id: 2,
            title: Some("OnDisk".into()),
            artist: Some("A".into()),
            album: Some("Alb".into()),
            genre: Some("Rock".into()),
            duration_secs: 1.0,
            remote_source: None,
            original_date: 0,
            release_date: 0,
            loudness: None,
            format: None,
            album_key: crate::views::albums::test_album_key(Some("Alb")),
            ..Default::default()
        },
    ];
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    let badge_visible = |rt: &Runtime<State>, key: &str| {
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some(key) && e.opacity > 0.01)
    };
    assert!(
        badge_visible(&rt, "track-remote-1"),
        "a remote track's row should show the remote badge"
    );
    assert!(
        !badge_visible(&rt, "track-remote-2"),
        "a local track's row should not show a remote badge"
    );
    let help = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("track-remote-1"))
        .and_then(|e| e.help);
    assert_eq!(
        help.as_deref(),
        Some("Streams from listen.home.lan"),
        "the remote badge's hover tooltip should name the source host"
    );
}

/// The Tracks page genuinely reflows with its content-pane width (the old
/// app's TrackList hides the artist/album columns below `sm`): on a narrow
/// pane the artist moves under the title into a `track-titleblock` that the
/// wide layout never builds. It is width-driven via `cx.layout_size`, which
/// reads the *prior* frame, hence two frames before asserting. The sidebar is
/// collapsed so the content pane tracks the window width deterministically.
#[test]
fn tracks_reflow_to_a_compact_subtitle_layout_when_narrow() {
    let seed = || {
        let host = PlayerHandle::offline();
        host.open_folder(&testdata_dir()).expect("scan testdata");
        let mut s = State::new(host);
        s.sidebar_collapsed = true; // pane ≈ window width, no sidebar variance
        // Show the content pane directly: a narrow (< 640) window is mobile
        // single-pane, where the menu is otherwise home, the reflow we assert
        // is the content pane's, which on mobile spans the whole window.
        s.mobile_show_content = true;
        s
    };
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };

    // Narrow window → compact rows (artist as subtitle).
    let mut rt = Runtime::new(seed(), view, (600.0, 720.0), env);
    rt.frame(0.0); // establish layout
    rt.frame(0.0); // second frame reads last frame's pane width → compact
    assert!(
        rt.find("track-titleblock").is_some(),
        "a narrow pane uses the compact (artist-as-subtitle) track rows"
    );

    // Wide window → full columns, no subtitle block.
    let mut rt = Runtime::new(seed(), view, (1200.0, 720.0), env);
    rt.frame(0.0);
    rt.frame(0.0);
    assert!(
        rt.find("track-titleblock").is_none(),
        "a wide pane keeps the artist/album columns (no subtitle block)"
    );
}

/// A populated queue renders both bands, the manual "Next in queue" (with a
/// drag grip, remove ✕, and Clear) and the "Next from <context>" remainder.
#[test]
fn populated_queue_renders_both_bands_with_controls() {
    let host = PlayerHandle::offline();
    host.open_folder(&testdata_dir()).expect("scan testdata");
    let mut s = State::new(host);
    s.sidebar_collapsed = false; // deterministic, don't depend on persisted config
    let ids: Vec<u32> = s.library.iter().take(5).map(|t| t.id).collect();
    assert!(ids.len() >= 5, "testdata has enough tracks for the bands");
    s.now_playing_id = Some(ids[0]);
    s.up_next = ids[1..3].to_vec(); // two manual rows
    s.context_ids = ids[3..].to_vec(); // context rows
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(
        rt.find("queue-next-in-queue").is_some(),
        "the manual band header renders"
    );
    assert!(
        rt.find("queue-next-from").is_some(),
        "the context band header renders"
    );
    assert!(rt.find("clear-queue").is_some(), "Clear is offered");
    // Rows are keyed by position: two manual rows at indices 0,1; two context
    // rows at upcoming slots 3,4 (the 2 manual rows precede them).
    assert!(
        rt.find("queue-manual-0").is_some(),
        "a manual queue row renders"
    );
    assert!(
        rt.find("grip-0").is_some(),
        "the manual row has a drag grip"
    );
    assert!(
        rt.find("remove-0").is_some(),
        "the manual row has a remove control"
    );
    assert!(
        rt.find("queue-context-3").is_some(),
        "a context row renders"
    );
    assert!(
        rt.find("grip-2").is_none(),
        "context rows are not reorderable (only the 2 manual rows have grips)"
    );
}

/// A track that appears more than once in the context, e.g. the same
/// recording in several formats, as the test library has, must still produce
/// two independently-addressable rows. Queue rows are keyed by position, not
/// track id, so duplicate ids never collide into one key.
#[test]
fn a_repeated_track_in_the_context_yields_distinct_rows() {
    let host = PlayerHandle::offline();
    host.open_folder(&testdata_dir()).expect("scan testdata");
    let mut s = State::new(host);
    s.sidebar_collapsed = false;
    let id = s.library[0].id;
    s.now_playing_id = Some(id);
    s.context_ids = vec![id, id]; // the same track twice
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    // No manual band → the two context rows are upcoming slots 1 and 2.
    assert!(
        rt.find("queue-context-1").is_some(),
        "first context row is addressable by its position"
    );
    assert!(
        rt.find("queue-context-2").is_some(),
        "the second (duplicate-id) context row is addressable by its position"
    );
}

/// A very deep context (a thousand-track playlist / all-library shuffle) is VIRTUALIZED: the
/// rail builds only the rows in (and just around) its viewport, far fewer than the
/// `CONTEXT_CAP` model cap, so the sidebar's per-frame cost stays flat however long the queue
/// runs. The "+N more" summary caps the model above the context rows; it sits at the top, so
/// it mounts once scrolled to.
#[test]
fn a_deep_context_virtualizes_to_a_window_with_a_more_row_at_the_top() {
    use crate::views::queue::CONTEXT_CAP;
    let host = PlayerHandle::offline();
    host.open_folder(&testdata_dir()).expect("scan testdata");
    let mut s = State::new(host);
    s.sidebar_collapsed = false;
    let id = s.library[0].id;
    s.now_playing_id = Some(id);
    // A thousand upcoming rows (rows are keyed by position, so one id is fine).
    s.context_ids = vec![id; 1000];
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    rt.frame(1.0); // fill the overscan window
    let built = rt
        .elements()
        .into_iter()
        .filter(|e| {
            e.key
                .as_deref()
                .is_some_and(|k| k.starts_with("queue-context-body-"))
        })
        .count();
    // The win: only a viewport window builds, strictly fewer than the 150-cap the old rail
    // laid out every frame.
    assert!(
        built > 0 && built < CONTEXT_CAP,
        "the deep context virtualizes to a viewport window, not all {CONTEXT_CAP} rows, got {built}"
    );
    // The "+N more" row caps the model above the context band (at the top); scroll up to it.
    rt.update(|_, tx| tx.scroll_to_instant("queue-content", 0.0, 0.0));
    rt.frame(2.0);
    rt.frame(3.0);
    assert!(
        rt.find("queue-context-more").is_some(),
        "scrolled to the top, the dropped rows are summarised by a +N more row"
    );
}

/// An empty queue in the sidebar rail shows NO "your queue is empty" copy: the
/// line was just noise pinned above the now-playing panel. The queue container
/// stays (reserving the flex space between the nav and the panel), it simply has
/// no empty-state text child.
#[test]
fn empty_queue_sidebar_shows_no_empty_text() {
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(
        rt.find("queue").is_some(),
        "the sidebar rail still reserves the queue's flex space"
    );
    assert!(
        rt.find("queue-empty").is_none(),
        "an empty queue shows no empty-state text in the sidebar"
    );
}

/// The sidebar's top strip is a window-drag band of the SAME height as the title
/// bar, so the window can be dragged from the sidebar's top too, not just from the
/// title-bar band over the content (it was previously dead padding, the one part
/// of the top band that did not move the window). Comparing the two presented
/// heights keeps the assertion unit-agnostic.
#[test]
fn sidebar_top_strip_is_a_drag_band_matching_the_titlebar() {
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    let (strip, _) = rt
        .presented("sidebar-drag")
        .expect("the sidebar's top drag strip renders");
    let (band, _) = rt
        .presented("titlebar")
        .expect("the title bar band renders");
    // Rects are [x, y, w, h]: the sidebar strip's height matches the title bar's.
    assert!(
        (strip[3] - band[3]).abs() < 0.5,
        "the sidebar drag strip height ({}) must match the title-bar band ({})",
        strip[3],
        band[3]
    );
}

/// A `State` with a populated queue backed by a RECORDING host, so the
/// `Command` a click/drag dispatches can be read back with
/// `host.recorded_commands()`. The library is empty, rows render as "Unknown"
/// but stay clickable, and the command carries the row index, not the title.
fn recording_queue_state(up_next: &[u32], context_ids: &[u32]) -> State {
    let mut s = State::new(PlayerHandle::recording());
    s.sidebar_collapsed = false;
    s.up_next = up_next.to_vec();
    s.context_ids = context_ids.to_vec();
    s
}

/// Click (press + release, no travel) the element keyed `key`, then advance a
/// frame so its `on_press` dispatches.
fn click(rt: &mut Runtime<State>, key: &str) {
    let (x, y) = rt
        .find(key)
        .unwrap_or_else(|| panic!("element {key} not found"));
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
}

// ── Mobile (narrow-window) single-pane layout ────────────────────────────
// The original's `useCollapsibleSidebar`: under a 640 px window it is
// `isMobile`, the sidebar is the full-width "menu" home view, a nav tap
// flips to full-screen content (`mobileShowContent`), and a back bar returns.
// Collapse and the resize handle are desktop-only. See the original's
// `MainLayout` / `LeftSidebar` / `NavBar`.

/// The responsive breakpoint has exactly one reader: `ui::Viewport::from_width`.
/// Every other "are we mobile?" decision must go through `Viewport` / `LayoutMode`,
/// never a bespoke constant or a hand-rolled width-vs-640 comparison. This keeps
/// the responsive mode one enforced concept across the whole app, not just the
/// sidebar. (Companion to `dropdowns_only_use_the_shared_component`.)
///
/// Scans every `src/**/*.rs`, comments stripped. A line is skipped if it contains
/// the `contains` call so this scanner's own predicate lines, which necessarily
/// hold the banned substrings, never self-flag while `main.rs` (where the scanner
/// lives and where `view()` decides mobile) stays in scope. A bare 640 literal is
/// NOT an offense: it is a legitimate window HEIGHT in several test viewports; only
/// a comparison against 640 is.
#[test]
fn mobile_is_only_decided_through_the_viewport() {
    use std::path::PathBuf;
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut offenders = Vec::new();
    let mut stack = vec![src.clone()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read src dir") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let rel = path
                .strip_prefix(&src)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let is_ui = rel == "ui.rs";
            let text = std::fs::read_to_string(&path).expect("read src file");
            for (i, line) in text.lines().enumerate() {
                let code = line.split("//").next().unwrap_or("");
                // Skip the scanner's own predicate lines (and any incidental string
                // search), so the banned substrings in this test do not self-flag.
                if code.contains(".contains(") {
                    continue;
                }
                // Offender messages must NOT themselves contain the banned
                // substrings (these lines lack the contains call, so they are
                // scanned): keep them token-free so the scanner never self-flags.
                let here = |msg: &str| format!("{rel}:{} {} // {}", i + 1, line.trim(), msg);
                // (a) the breakpoint symbol may be read only inside ui.rs.
                if !is_ui && code.contains("breakpoint::MOBILE") {
                    offenders.push(here(
                        "reads the breakpoint symbol outside ui.rs; use ui::Viewport",
                    ));
                }
                // (b) nobody may re-introduce a bespoke breakpoint constant.
                if code.contains("MOBILE_BREAKPOINT") {
                    offenders.push(here(
                        "declares a bespoke breakpoint const; use ui::Viewport",
                    ));
                }
                // (c) no hand-rolled width/breakpoint comparison outside ui.rs.
                if !is_ui
                    && (code.contains("< 640")
                        || code.contains("<= 640")
                        || code.contains("> 640")
                        || code.contains(">= 640")
                        || code.contains("<640")
                        || code.contains("<=640")
                        || code.contains(">640")
                        || code.contains(">=640")
                        || code.contains("640 <")
                        || code.contains("640 >")
                        || code.contains("640<")
                        || code.contains("640>"))
                {
                    offenders.push(here(
                        "hand-rolls a width/breakpoint comparison; use ui::Viewport",
                    ));
                }
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "[ADR 0010: docs/adr/0010-responsive-only-through-viewport.md] responsive checks must go \
         through ui::Viewport, not a bespoke breakpoint:\n{}",
        offenders.join("\n")
    );
}

/// Boot `view` at a logical window size, settling two frames so the root's
/// committed width drives the mobile branch (the first frame reads no prior
/// layout and falls back to desktop).
fn booted(w: f32, h: f32, mutate: impl FnOnce(&mut State)) -> Runtime<State> {
    let mut s = State::new(PlayerHandle::recording());
    s.sidebar_collapsed = false;
    // Pin the nav visible explicitly rather than relying on the loaded default.
    s.nav_hidden = Vec::new();
    s.library = vec![album_track(1, "T1"), album_track(2, "T2")];
    mutate(&mut s);
    let mut rt = Runtime::new(
        s,
        view,
        (w, h),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    rt.frame(0.0);
    rt
}

#[test]
fn a_narrow_window_shows_only_the_sidebar_menu() {
    let rt = booted(500.0, 720.0, |_| {});
    assert!(
        rt.find("sidebar").is_some(),
        "the menu (sidebar) is the mobile home view"
    );
    assert!(
        rt.find("content").is_none(),
        "the content pane is hidden until a nav tap"
    );
    assert!(
        rt.find("sidebar-resize").is_none(),
        "no resize handle on mobile"
    );
    assert!(rt.find("grabber").is_none(), "no collapse rail on mobile");
}

#[test]
fn a_mobile_nav_tap_switches_to_full_width_content() {
    let mut rt = booted(500.0, 720.0, |_| {});
    click(&mut rt, "nav-albums");
    rt.frame(0.0);
    assert!(
        rt.state.mobile_show_content,
        "a nav tap reveals the content"
    );
    assert!(matches!(rt.state.route, Route::Albums), "and routes to it");
    assert!(
        rt.find("sidebar").is_none(),
        "the sidebar yields to the content"
    );
    let content = rt.presented("content").expect("content renders").0;
    assert!(
        content[2] > 480.0,
        "content fills the window width, got {}",
        content[2]
    );
}

#[test]
fn the_mobile_back_bar_returns_to_the_menu() {
    let mut rt = booted(500.0, 720.0, |s| {
        s.route = Route::Albums;
        s.mobile_show_content = true;
    });
    assert!(
        rt.find("mobile-back").is_some(),
        "the content view offers a back control"
    );
    click(&mut rt, "mobile-back");
    rt.frame(0.0);
    assert!(!rt.state.mobile_show_content, "back returns to the menu");
    assert!(
        rt.find("sidebar").is_some(),
        "the sidebar menu is shown again"
    );
}

/// On the mobile CONTENT screen the back arrow lives IN the title bar and still
/// coexists with the trailing scan-activity and remote (cloud) indicators
/// without overflowing: the scan widget picks its narrow variant from the band
/// width. Swept across phone widths.
#[test]
fn the_mobile_title_bar_fits_back_scan_and_cloud() {
    for w in [360.0_f32, 420.0, 540.0] {
        let rt = booted(w, 760.0, |s| {
            s.route = Route::Albums;
            s.mobile_show_content = true;
            s.scan_progress = Some(ScanProgress {
                phase: soul_player_host::ScanPhase::Extracting,
                done: 1024,
                total: 1210,
            });
            s.sources.push(online_remote_status("http://cloud.test"));
        });
        assert!(
            rt.find("mobile-back").is_some(),
            "@{w}: back lives in the band"
        );
        assert!(
            rt.find("titlebar-scan").is_some(),
            "@{w}: the scan widget shows"
        );
        assert!(
            rt.find("remote-health-indicator").is_some(),
            "@{w}: the cloud indicator shows"
        );
        let over = horizontal_overflows(&rt, w);
        assert!(
            over.is_empty(),
            "@{w}pt: the mobile title bar overflowed:\n{}",
            over.join("\n")
        );
    }
}

/// The mobile menu is a launcher, not a rail: it shows NO selection chrome.
/// Even on a route that would light a tab on desktop, the menu drops every nav
/// dot (option B) so nothing reads as "selected".
#[test]
fn the_mobile_menu_drops_the_nav_selection_dots() {
    // Narrow window + menu shown, on the Albums route (a desktop rail would
    // fill the Albums dot).
    let rt = booted(500.0, 720.0, |s| s.route = Route::Albums);
    assert!(rt.find("sidebar").is_some(), "the mobile menu renders");
    for key in [
        "nav-home-dot",
        "nav-albums-dot",
        "nav-artists-dot",
        "nav-playlists-dot",
        "nav-genres-dot",
        "nav-library-dot",
    ] {
        assert!(
            rt.find(key).is_none(),
            "{key} must not render on the mobile menu (no selection chrome)"
        );
    }
}

/// The desktop rail keeps its nav dots (the selection indicator): the menu-only
/// suppression must not leak onto desktop.
#[test]
fn the_desktop_rail_keeps_the_nav_selection_dots() {
    // A wide window boots the desktop rail (booted sets sidebar_collapsed = false).
    let rt = booted(1100.0, 720.0, |s| s.route = Route::Albums);
    assert!(
        rt.find("nav-albums-dot").is_some(),
        "the rail shows the active nav dot"
    );
    assert!(
        rt.find("nav-home-dot").is_some(),
        "the rail shows every nav dot"
    );
}

/// The sidebar "Up Next" queue rows must left-align their covers with the
/// now-playing panel's cover (both at the 16pt pane inset), not the old
/// grip-pushed ~36pt. Mirrors the original's `QueueSection` (`px-4` list) +
/// `NowPlayingPanel` (`p-4`) sharing one left edge.
#[test]
fn queue_row_covers_left_align_with_the_now_playing_cover() {
    let mut s = State::new(PlayerHandle::recording());
    s.sidebar_collapsed = false;
    s.library = vec![
        album_track(1, "A"),
        album_track(2, "B"),
        album_track(3, "C"),
        album_track(4, "D"),
    ];
    s.now_playing_id = Some(1);
    s.playing = true;
    s.up_next = vec![2];
    s.context_ids = vec![3, 4];
    s.context_len = 4;
    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    let np = rt
        .presented("np-cover")
        .expect("now-playing cover renders")
        .0;
    let man = rt
        .presented("qcover-m-0")
        .expect("manual queue cover renders")
        .0;
    // First context row: k = manual_len(1) + 0 + 1 = 2.
    let ctx = rt
        .presented("qcover-c-2")
        .expect("context queue cover renders")
        .0;
    assert!(
        (np[0] - man[0]).abs() < 0.5,
        "manual queue cover (x={}) left-aligns with the now-playing cover (x={})",
        man[0],
        np[0]
    );
    assert!(
        (np[0] - ctx[0]).abs() < 0.5,
        "context queue cover (x={}) left-aligns with the now-playing cover (x={})",
        ctx[0],
        np[0]
    );
}

/// End-to-end regression for #721 ("edited album cover doesnt show in queue"): drive the REAL
/// sidebar queue + now-playing bar through the app `view`, with a user-set custom cover on the
/// now-playing album, and confirm every rendered row of that album resolves to the album's one
/// `MediaRequest::Custom` key (the exact request each `qcover-*` / `np-cover` element issues, since
/// a rendered element carries no readable texture identity). A second album with NO custom cover is
/// the control: it must still resolve to its normal shared `AlbumCover`, proving the override is
/// album-specific and did not regress ordinary resolution. The tracks are art-LESS, the reported
/// case ("albums with no cover image"), so before the fix these rows showed the default graphic.
#[test]
fn queue_and_now_playing_render_the_custom_album_cover_e2e() {
    use crate::covers::AlbumIdentity;
    use crate::media::MediaRequest;
    use crate::media::store_wrapper::custom_stem;
    use crate::views::detail_page::entity_of_album;
    use crate::views::player::cover_request;

    // Two durable albums under one source. Album A (uid 9) is ART-LESS and gets a user "Edit
    // Artwork" cover (the exact #721 case: without the override its rows show the default graphic).
    // Album B (uid 10) is ARTED and has no custom cover: the control, which must keep resolving to
    // its normal shared `AlbumCover` (an art-less no-custom track would instead resolve to the
    // seeded `Generated` gradient, so the control is deliberately arted).
    let track = |id: u32, album_uid: u32, has_art: bool| TrackView {
        id,
        title: Some(format!("Track {id}")),
        album: Some(std::sync::Arc::from(if album_uid == 9 {
            "Album A"
        } else {
            "Album B"
        })),
        album_key: album_uid,
        album_ref: Some(soul_player_host::AlbumUidRef {
            source_uid: 7,
            album_uid,
        }),
        has_art,
        ..Default::default()
    };
    let mut s = State::new(PlayerHandle::recording());
    s.sidebar_collapsed = false;
    // Now playing A/1; manual up-next A/2; context A/3 (all art-less Album A) then arted B/4.
    s.library = vec![
        track(1, 9, false),
        track(2, 9, false),
        track(3, 9, false),
        track(4, 10, true),
    ];
    s.now_playing_id = Some(1);
    s.playing = true;
    s.up_next = vec![2];
    s.context_ids = vec![3, 4];
    s.context_len = 4;

    // The user edits Album A's cover (store-less presence: `has_custom` true, no disk I/O).
    let entity_a = entity_of_album(&AlbumIdentity::Uid {
        source_uid: 7,
        album_uid: 9,
    });
    s.media.note_present_for_test(custom_stem(&entity_a));

    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);

    // The REAL views mounted the covers (not a unit-level call): the now-playing bar and the two
    // queue bands. Context slot `k` = manual_len(1) + j + 1, so A/3 -> k=2, B/4 -> k=3.
    assert!(
        rt.presented("np-cover").is_some(),
        "now-playing bar cover renders"
    );
    assert!(
        rt.presented("qcover-m-0").is_some(),
        "manual queue row (A/2) renders"
    );
    assert!(
        rt.presented("qcover-c-2").is_some(),
        "context queue row (A/3) renders"
    );
    assert!(
        rt.presented("qcover-c-3").is_some(),
        "context queue row (B/4, the control) renders"
    );

    // Every rendered row of custom-covered Album A resolves to the ONE `Custom` key: the
    // now-playing bar (A/1), the manual up-next (A/2), and the context row (A/3).
    let want_a = MediaRequest::Custom(entity_a);
    for id in [1u32, 2, 3] {
        assert_eq!(
            cover_request(&rt.state, id),
            want_a,
            "A/{id} shows the edited cover on its rendered surface (#721)"
        );
    }
    // Control: Album B (no custom cover) still resolves to its normal shared album key, so the
    // override is album-specific and ordinary resolution is intact.
    assert_eq!(
        cover_request(&rt.state, 4),
        MediaRequest::AlbumCover {
            source_uid: 7,
            album_uid: 10,
        },
        "an album without a custom cover is unchanged"
    );
}

/// The hover highlight is an inset rounded "pill" on the row body, not an
/// edge-to-edge bar, and the drag grip stays hidden until the row is hovered,
/// so the resting queue reads as a clean, aligned list.
#[test]
fn a_resting_queue_row_hides_its_grip_and_the_pill_is_inset() {
    let mut s = State::new(PlayerHandle::recording());
    s.sidebar_collapsed = false;
    s.library = vec![
        album_track(1, "A"),
        album_track(2, "B"),
        album_track(3, "C"),
    ];
    s.up_next = vec![1];
    s.context_ids = vec![2, 3];
    s.context_len = 3;
    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    rt.frame(0.0);
    // The grip is revealed only on hover: hidden (opacity ~0) at rest.
    let (_, grip_rest) = rt.presented("grip-0").expect("grip renders");
    assert!(
        grip_rest < 0.05,
        "the drag grip is hidden at rest, got opacity {grip_rest}"
    );
    // The hover pill (row body) is inset on BOTH sides and starts a small
    // padding (8 pt) to the LEFT of the 16 pt cover, so the highlight has
    // breathing room, rather than spanning the full width or hugging the
    // cover's edge.
    let body = rt
        .presented("queue-manual-body-0")
        .expect("row body renders")
        .0;
    let sidebar = rt.presented("sidebar").expect("sidebar renders").0;
    assert!(
        (body[0] - 8.0).abs() < 0.5,
        "the pill starts 8 pt in (left of the 16 pt cover), got {}",
        body[0]
    );
    assert!(
        body[0] + body[2] <= sidebar[0] + sidebar[2] - 4.0,
        "the pill is inset from the sidebar's right edge (body ends at {}, sidebar at {})",
        body[0] + body[2],
        sidebar[0] + sidebar[2]
    );
}

// ── Keyboard & accessibility ─────────────────────────────────────────────

/// The album page orders by (disc, track) whatever the library sort, numbers
/// rows by the TAGGED track number, and draws one header per disc
/// ("Disc 2 · Liyue") when the album has more than one disc.
#[test]
fn album_detail_orders_by_disc_and_draws_disc_headers() {
    let _locale = config::use_test_locale("en");
    let t = |id: u32, title: &str, disc: u16, track: u16, sub: &str| soul_player_host::TrackView {
        id,
        title: Some(title.into()),
        artist: Some("HOYO-MiX".into()),
        album: Some("Box".into()),
        album_key: 7,
        disc_no: disc,
        track_no: track,
        disc_count: 2,
        disc_subtitle: Some(sub.into()),
        duration_secs: 90.0,
        ..Default::default()
    };
    let mut s = State::new(PlayerHandle::offline());
    // Title-sorted library order: Intro, Reprise, Theme.
    s.library = vec![
        t(1, "Intro", 1, 5, "Mondstadt"),
        t(3, "Reprise", 2, 1, "Liyue"),
        t(2, "Theme", 1, 6, "Mondstadt"),
    ];
    s.route = Route::Album;
    s.open_album = Some(AlbumRef {
        key: 7,
        name: "Box".into(),
        album: None,
    });
    let env = Env {
        system_dark: true,
        scale: 1.0,
    };
    let mut rt = Runtime::new(s, view, (1200.0, 900.0), env);
    rt.frame(0.0);
    rt.frame(0.0);
    // Display order is (disc, track): Intro (d1 t5, id 1), Theme (d1 t6, id 2),
    // Reprise (d2 t1, id 3). Rows key by track id (the shared row), so look them up
    // by id; each row's accessible label leads with its title.
    let label = |id: u32| {
        el_info(&rt, &format!("track-{id}"))
            .label
            .unwrap_or_default()
    };
    assert!(
        label(1).starts_with("Intro"),
        "id 1 is Intro, got {:?}",
        label(1)
    );
    assert!(
        label(2).starts_with("Theme"),
        "id 2 is Theme, got {:?}",
        label(2)
    );
    assert!(
        label(3).starts_with("Reprise"),
        "id 3 is Reprise, got {:?}",
        label(3)
    );
    let no = |id: u32| el_info(&rt, &format!("track-num-{id}")).text;
    assert_eq!(
        (no(1), no(2), no(3)),
        (Some("5".into()), Some("6".into()), Some("1".into())),
        "the leading cell shows each track's per-disc NUMBER, not a running index"
    );
    assert_eq!(
        el_info(&rt, "album-disc-1-title").text.as_deref(),
        Some("Disc 1 · Mondstadt")
    );
    assert_eq!(
        el_info(&rt, "album-disc-2-title").text.as_deref(),
        Some("Disc 2 · Liyue")
    );
    assert_eq!(
        el_info(&rt, "album-disc-1-dur").text.as_deref(),
        Some("3 min")
    );
    let y = |k: &str| el_info(&rt, k).rect[1];
    assert!(
        y("album-disc-1") < y("track-1"),
        "disc-1 header tops disc 1"
    );
    assert!(
        y("track-1") < y("track-2"),
        "within disc 1, track 5 (Intro) precedes track 6 (Theme)"
    );
    assert!(y("track-2") < y("album-disc-2") && y("album-disc-2") < y("track-3"));
}

/// A single-disc album draws no disc header.
#[test]
fn single_disc_album_has_no_disc_header() {
    let _locale = config::use_test_locale("en");
    let mut s = State::new(PlayerHandle::offline());
    s.library = vec![soul_player_host::TrackView {
        id: 1,
        title: Some("Solo".into()),
        album: Some("One".into()),
        album_key: 3,
        disc_no: 1,
        track_no: 1,
        disc_count: 1,
        duration_secs: 60.0,
        ..Default::default()
    }];
    s.route = Route::Album;
    s.open_album = Some(AlbumRef {
        key: 3,
        name: "One".into(),
        album: None,
    });
    let env = Env {
        system_dark: true,
        scale: 1.0,
    };
    let mut rt = Runtime::new(s, view, (1200.0, 900.0), env);
    rt.frame(0.0);
    assert!(rt.find("track-1").is_some());
    assert!(rt.find("album-disc-1").is_none());
}

/// The key of the currently-focused element, from the a11y element tree.
fn focused_key(rt: &Runtime<State>) -> Option<String> {
    rt.elements()
        .into_iter()
        .find(|e| e.focused)
        .and_then(|e| e.key)
}

/// Find the rendered element keyed `key`.
fn el_info(rt: &Runtime<State>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("no element keyed {key}"))
}

/// Press a key and advance a frame (keys dispatch on the next frame).
fn key(rt: &mut Runtime<State>, k: Key) {
    rt.key(KeyEvent {
        key: k,
        mods: Mods::default(),
    });
    rt.frame(0.0);
}

/// How many album cards sit in the top row (same y as the highest card), the
/// grid's current column count, read from the drawn card centres.
fn first_row_count(rt: &Runtime<State>, n: u32) -> usize {
    let pts: Vec<(f32, f32)> = (0..n)
        .filter_map(|i| rt.find(&format!("album-{i}")))
        .collect();
    let Some(top) = pts.iter().map(|p| p.1).reduce(f32::min) else {
        return 0;
    };
    pts.iter().filter(|p| (p.1 - top).abs() < 5.0).count()
}

/// End-to-end: a Ctrl/⌘ chord driven through the real `Runtime::key` dispatch
/// (not a direct `handle_key` call) reaches the zoom handler and zooms. This is
/// the live key path; the unit test above can only prove the handler's logic.
#[test]
fn e2e_ctrl_chord_zooms_reflows_and_resets_via_the_runtime_key_path() {
    let _g = config::use_test_config_dir();
    let mut s = State::new(PlayerHandle::offline());
    s.ui_zoom = 1.0;
    s.route = Route::Albums;
    s.sidebar_collapsed = false;
    // 18 distinct albums so the grid is multi-column and can reflow.
    s.library = (1..=18u32)
        .map(|a| soul_player_host::TrackView {
            id: a,
            title: Some(format!("T{a}")),
            artist: Some("A".into()),
            album: Some(format!("Album {a:02}").into()),
            genre: Some("Rock".into()),
            duration_secs: 1.0,
            remote_source: None,
            original_date: 0,
            release_date: 0,
            loudness: None,
            format: None,
            album_key: crate::views::albums::test_album_key(Some(&format!("Album {a:02}"))),
            ..Default::default()
        })
        .collect();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1400.0, 900.0), env);
    // `Runtime::new` doesn't wire `AppSpec::on_key`; the live app does. Set it so
    // the chord routes exactly as it does in production.
    rt.on_key = Some(handle_key);
    rt.frame(0.0);
    rt.frame(0.0);
    let base_cols = first_row_count(&rt, 18);
    assert!(
        base_cols >= 3,
        "a wide window starts multi-column, got {base_cols}"
    );

    // Drive the REAL key path (Ctrl/⌘ chords): five `=` steps → 150 %.
    let chord = |rt: &mut Runtime<State>, c: char| {
        rt.key(KeyEvent {
            key: Key::Command(c),
            mods: Mods {
                cmd: true,
                ctrl: !cfg!(target_os = "macos"),
                ..Mods::default()
            },
        });
        rt.frame(0.0);
    };
    for _ in 0..5 {
        chord(&mut rt, '=');
    }
    rt.frame(0.0);
    assert!(
        (rt.state.ui_zoom - 1.5).abs() < 1e-4,
        "five Ctrl+= steps zoom to 150 %, got {}",
        rt.state.ui_zoom
    );
    assert!(
        (rt.zoom() - 1.5).abs() < 1e-3,
        "the whole-app zoom is active at 150%, got {}",
        rt.zoom()
    );
    let zoomed_cols = first_row_count(&rt, 18);
    assert!(
        zoomed_cols < base_cols,
        "zooming reflows to fewer columns: {zoomed_cols} vs {base_cols}"
    );

    // Ctrl+0 resets the zoom and restores the original column count.
    chord(&mut rt, '0');
    rt.frame(0.0);
    assert_eq!(rt.state.ui_zoom, 1.0, "Ctrl+0 resets");
    assert!((rt.zoom() - 1.0).abs() < 1e-3, "back to 100% zoom");
    assert_eq!(
        first_row_count(&rt, 18),
        base_cols,
        "the column count is restored"
    );
}

#[test]
fn album_grid_rows_are_not_looser_than_columns() {
    // Regression: the card used to carry bottom padding that stacked on the
    // grid's row gap, so the space between rows read as larger than between
    // columns. The row gap must now be ≤ the column gap.
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    s.route = Route::Albums;
    s.library = (1..=18u32)
        .map(|a| soul_player_host::TrackView {
            id: a,
            title: Some(format!("T{a}")),
            artist: Some("A".into()),
            album: Some(format!("Album {a:02}").into()),
            genre: Some("Rock".into()),
            duration_secs: 1.0,
            remote_source: None,
            original_date: 0,
            release_date: 0,
            loudness: None,
            format: None,
            album_key: crate::views::albums::test_album_key(Some(&format!("Album {a:02}"))),
            ..Default::default()
        })
        .collect();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1400.0, 900.0), env);
    rt.frame(0.0);
    rt.frame(0.0);
    let rect = |k: &str| rt.presented(k).map(|r| r.0);
    let cols = first_row_count(&rt, 18);
    assert!(
        cols >= 2,
        "need multiple columns to compare gaps, got {cols}"
    );
    let a = rect("album-0").expect("first card present");
    let b = rect("album-1").expect("second card present");
    let below = rect(&format!("album-{cols}")).expect("first card of row 2 present");
    // [x, y, w, h]: column gap between cards 0 and 1; row gap between card 0 and
    // the card directly beneath it (the first of the next row).
    let col_gap = b[0] - (a[0] + a[2]);
    let row_gap = below[1] - (a[1] + a[3]);
    assert!(row_gap > 0.0, "rows are separated (got {row_gap})");
    assert!(
        row_gap <= col_gap + 1.0,
        "row gap ({row_gap:.1}) must not exceed column gap ({col_gap:.1})"
    );
}

#[test]
fn zoom_step_snaps_to_the_grid_and_clamps() {
    assert!((stepped_zoom(1.0, 1) - 1.1).abs() < 1e-4, "one step in");
    assert!(
        (stepped_zoom(1.5, -1) - 1.4).abs() < 1e-4,
        "one step out, above 100 %"
    );
    assert!(
        (stepped_zoom(1.0, -1) - 0.9).abs() < 1e-4,
        "one step out from 100 % now goes below it (sub-fit zoom)"
    );
    assert_eq!(stepped_zoom(2.0, 1), MAX_ZOOM, "clamps at the ceiling");
    assert_eq!(
        stepped_zoom(MIN_ZOOM, -1),
        MIN_ZOOM,
        "stepping out at the floor holds at the floor"
    );
    assert_eq!(stepped_zoom(1.95, 1), MAX_ZOOM, "a near-max step clamps");
    assert_eq!(sane_zoom(f32::NAN), 1.0, "non-finite → 100 %");
    assert_eq!(sane_zoom(5.0), MAX_ZOOM, "out-of-range clamps up");
    assert_eq!(
        sane_zoom(0.1),
        MIN_ZOOM,
        "below-range clamps down to the floor"
    );
}

/// Sub-100% zoom (fit more on screen) is reachable now that the whole app zooms via Rune's
/// `cx.zoom` (the old content-only wrapper floored at 100%): `set_zoom` reaches 50% and it
/// drives the Runtime's host zoom.
#[test]
fn app_zoom_goes_below_100_percent() {
    let _g = config::use_test_config_dir();
    let mut s = State::new(PlayerHandle::offline());
    s.ui_zoom = 1.0;
    set_zoom(&mut s, 0.5);
    assert!((s.ui_zoom - 0.5).abs() < 1e-4, "set_zoom reaches 50%");
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    assert!(
        (rt.zoom() - 0.5).abs() < 1e-3,
        "the Runtime host zoom reflects sub-100% zoom, got {}",
        rt.zoom()
    );
}

/// A primary-modifier chord (Ctrl elsewhere, ⌘ on macOS), the form a real
/// `Key::Command(c)` carries, which `handle_key`'s zoom arms match.
fn cmd_chord(c: char) -> KeyEvent {
    KeyEvent {
        key: Key::Command(c),
        mods: Mods {
            cmd: true,
            ctrl: !cfg!(target_os = "macos"),
            ..Mods::default()
        },
    }
}

#[test]
fn ctrl_chords_zoom_the_content_and_reset() {
    // `set_zoom` persists, so isolate the config file from the real one.
    let _g = config::use_test_config_dir();
    let mut s = State::new(PlayerHandle::offline());
    s.ui_zoom = 1.0;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    // `Runtime::new` doesn't wire `AppSpec::on_key`; wire it so the chord routes
    // through `Runtime::key` exactly as it does in the live app.
    rt.on_key = Some(handle_key);
    rt.frame(0.0);
    let hit = |rt: &mut Runtime<State>, c: char| {
        rt.key(cmd_chord(c));
        rt.frame(0.0);
    };
    hit(&mut rt, '='); // Ctrl/⌘ +
    assert!((rt.state.ui_zoom - 1.1).abs() < 1e-4, "Ctrl+= zooms in");
    hit(&mut rt, '=');
    assert!((rt.state.ui_zoom - 1.2).abs() < 1e-4, "again → 120 %");
    hit(&mut rt, '-'); // Ctrl/⌘ -
    assert!((rt.state.ui_zoom - 1.1).abs() < 1e-4, "Ctrl+- zooms out");
    hit(&mut rt, '0'); // Ctrl/⌘ 0
    assert_eq!(rt.state.ui_zoom, 1.0, "Ctrl+0 resets to 100 %");
}

#[test]
fn ctrl_zoom_reflows_the_album_grid_into_fewer_columns() {
    fn distinct_album(id: u32) -> soul_player_host::TrackView {
        soul_player_host::TrackView {
            id,
            title: Some(format!("T{id}")),
            artist: Some("A".into()),
            album: Some(format!("Album {id:02}").into()),
            genre: Some("Rock".into()),
            duration_secs: 1.0,
            remote_source: None,
            original_date: 0,
            release_date: 0,
            loudness: None,
            format: None,
            album_key: crate::views::albums::test_album_key(Some(&format!("Album {id:02}"))),
            ..Default::default()
        }
    }
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    s.route = Route::Albums;
    s.ui_zoom = 1.0; // don't depend on any persisted zoom
    s.library = (1..=24).map(distinct_album).collect();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    // Two frames so the grid reads its committed (post-zoom) width, not the fallback.
    let mut rt = Runtime::new(s, view, (1400.0, 900.0), env);
    rt.frame(0.0);
    rt.frame(0.0);
    assert!((rt.zoom() - 1.0).abs() < 1e-3, "starts at 100% zoom");
    let base_cols = first_row_count(&rt, 24);
    assert!(
        base_cols >= 3,
        "a wide window has several columns, got {base_cols}"
    );

    // Zoom to 150 %: `cx.zoom` lays the app out at window/1.5 → the grid re-columns to fewer.
    rt.update(|st: &mut State, _tx: &mut Tx| st.ui_zoom = 1.5);
    rt.frame(0.0);
    rt.frame(0.0);
    assert!(
        (rt.zoom() - 1.5).abs() < 1e-3,
        "the whole app is zoomed to 150 %"
    );
    let zoomed_cols = first_row_count(&rt, 24);
    assert!(
        zoomed_cols < base_cols,
        "zooming in reflows into fewer columns: {zoomed_cols} vs {base_cols}"
    );
}

/// A distinct album track for grid-layout tests, distinct artist AND album so
/// the same library fills either the Albums or the Artists grid with N cards.
fn grid_album(id: u32) -> soul_player_host::TrackView {
    soul_player_host::TrackView {
        id,
        title: Some(format!("T{id}")),
        artist: Some(format!("Artist {id:02}").into()),
        album: Some(format!("Album {id:02}").into()),
        genre: Some("Rock".into()),
        duration_secs: 1.0,
        remote_source: None,
        original_date: 0,
        release_date: 0,
        loudness: None,
        format: None,
        album_key: crate::views::albums::test_album_key(Some(&format!("Album {id:02}"))),
        ..Default::default()
    }
}

/// A few albums in a very tall window must sit at the top at natural height,
/// each wrapped row a row-gap below the last, not be spread down the viewport.
/// Regression: the browse grid used to BE the growing scroll element, so flexbox
/// stretched its wrapped lines (and the cards on them) to fill the height,
/// opening big empty bands between rows whenever the library didn't fill the
/// window. The scroll now wraps a natural-height grid.
#[test]
fn the_album_grid_packs_rows_to_the_top_of_a_tall_window() {
    let _locale = crate::config::use_test_locale("en");
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    s.route = Route::Albums;
    s.ui_zoom = 1.0;
    s.library = (1..=8).map(grid_album).collect(); // ~2 rows, far shorter than the window
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1200.0, 1600.0), env); // very tall
    rt.frame(0.0);
    rt.frame(0.0);
    // Positions via `rt.find` (one consistent anchor); width via the element rect.
    let (_x0, row1_y) = rt.find("album-0").expect("album-0 is laid out");
    // The second row: the highest card that sits clearly below row 1.
    let row2_y = (1..8u32)
        .filter_map(|i| rt.find(&format!("album-{i}")))
        .map(|(_x, y)| y)
        .filter(|&y| y > row1_y + 10.0)
        .fold(f32::MAX, f32::min);
    assert!(row2_y < f32::MAX, "eight albums wrap to a second row");
    let card_w = el_info(&rt, "album-0").rect[2];
    // Row-to-row pitch = one natural card (square cover `w` + a two-line caption)
    // plus the row gap. A stretched line (or stretched card) balloons this far
    // past the card's own width.
    let pitch = row2_y - row1_y;
    assert!(
        pitch <= card_w + 120.0,
        "rows a natural pitch apart, not spread: pitch={pitch:.0}, card_w={card_w:.0}"
    );
}

/// Zooming out reflows the album grid to fill the pane width: the top-row cards reach the pane's
/// right edge, not left short for the previous (larger) zoom. Measured from the cards' own drawn
/// positions against the window, since under Rune's `cx.zoom` the grid's growth-stack element
/// reports a rect in a scaled layer that is not a reliable right-edge reference. The column reflow
/// is covered separately by `ctrl_zoom_reflows_the_album_grid_into_fewer_columns`.
#[test]
fn zooming_out_fills_the_album_grid_width() {
    let _locale = crate::config::use_test_locale("en");
    let _g = config::use_test_config_dir(); // set_zoom would persist
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    s.route = Route::Albums;
    s.ui_zoom = 2.0; // start zoomed in: a small logical box → small cards
    s.library = (1..=24).map(grid_album).collect();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1400.0, 900.0), env);
    rt.frame(0.0);
    rt.frame(0.0); // settle at 200 %
    // Reset to 100 % and render a frame, as a Ctrl+0 keypress does.
    rt.update(|st: &mut State, _tx: &mut Tx| st.ui_zoom = 1.0);
    rt.frame(0.0);
    // The top row's furthest-right card edge, from the cards' own drawn rects.
    let r0_top = el_info(&rt, "album-0").rect[1];
    let mut max_right = f32::MIN;
    for e in rt.elements() {
        let is_card = e
            .key
            .as_deref()
            .and_then(|k| k.strip_prefix("album-"))
            .is_some_and(|rest| rest.parse::<u32>().is_ok());
        if is_card && (e.rect[1] - r0_top).abs() < 5.0 {
            max_right = max_right.max(e.rect[0] + e.rect[2]);
        }
    }
    // The cards reach the content pane's right edge (the window width less the pane's padding). A
    // grid still sized for the previous 200 % zoom would leave the top row far short of it.
    let pane_right = 1400.0 - 2.0 * crate::ui::space::PANE;
    assert!(
        max_right >= pane_right,
        "zooming out fills the album grid to the pane's right edge: top-row cards reach \
             {max_right:.0}, expected at least {pane_right:.0} in a 1400 pt window"
    );
}

/// The gap between a browse grid's right inner edge and the furthest-right card
/// on its TOP row, how many points of empty column the grid leaves on the right
/// at this window size. ~0 means the cards fill the width. Anchors to the true
/// top row (min y over the cards), not a specific card, so it is robust to draw
/// order. `grid_key` is e.g. `"albums-grid"`, `card_prefix` e.g. `"album-"`.
fn grid_right_slack(rt: &Runtime<State>, grid_key: &str, card_prefix: &str) -> f32 {
    let grid = el_info(rt, grid_key).rect; // [x, y, w, h]
    let inner_right = grid[0] + grid[2] - crate::ui::space::PANE;
    let cards: Vec<[f32; 4]> = rt
        .elements()
        .into_iter()
        .filter(|e| {
            e.key
                .as_deref()
                .and_then(|k| k.strip_prefix(card_prefix))
                .is_some_and(|rest| rest.parse::<u32>().is_ok())
        })
        .map(|e| e.rect)
        .collect();
    let top = cards.iter().map(|r| r[1]).fold(f32::MAX, f32::min);
    let max_right = cards
        .iter()
        .filter(|r| (r[1] - top).abs() < 5.0)
        .map(|r| r[0] + r[2])
        .fold(f32::MIN, f32::max);
    inner_right - max_right
}

/// Sweep a browse grid over many window widths AND the common desktop DPI scales,
/// returning the worst (largest) right-edge empty column found and where. The
/// exact-fill card width is fractional, so at unlucky width/scale combinations a
/// fixed-width card rounds a hair too wide and wraps the last column (a full empty
/// gap) or too narrow (a thin one); the flex cards must fill at every combination.
fn worst_grid_fill(
    route: Route,
    grid_key: &str,
    card_prefix: &str,
    scales: &[f32],
) -> (f32, f32, f32) {
    let mut worst = f32::MIN;
    let (mut worst_w, mut worst_scale) = (0.0f32, 0.0f32);
    for &scale in scales {
        // Irrational-ish step so the card width's fractional part varies across a
        // 1-to-8-column span (the 7-column 1316 case is where the bug first bit).
        for step in 0..12u32 {
            let win_w = 900.0 + step as f32 * 66.9;
            let mut s = State::new(PlayerHandle::offline());
            s.sidebar_collapsed = false;
            s.route = route;
            s.ui_zoom = 1.0;
            s.library = (1..=24).map(grid_album).collect();
            let env = Env {
                system_dark: true,
                scale,
            };
            let mut rt = Runtime::new(s, view, (win_w, 900.0), env);
            // Settle: the first frame sizes the grid from the fallback width (no
            // prior layout), so give the readback-driven width two more frames to
            // reach the committed pane width, the steady state the user sees.
            for _ in 0..3 {
                rt.frame(0.0);
            }
            let slack = grid_right_slack(&rt, grid_key, card_prefix);
            if slack > worst {
                worst = slack;
                worst_w = win_w;
                worst_scale = scale;
            }
        }
    }
    (worst, worst_w, worst_scale)
}

/// The Albums grid must fill its width at EVERY window size and DPI scale, not
/// only the lucky ones. One physical pixel of residual rounding is unavoidable
/// and invisible; a multi-point empty column (worst case a whole wrapped column)
/// is the bug the flex cards fix.
#[test]
fn the_album_grid_fills_the_width_at_every_size_and_scale() {
    let _locale = crate::config::use_test_locale("en");
    // Scale 1.0 is the coarsest rounding (most exposure); 2.0 the finest, the
    // two extremes of the physical-pixel grid the cards must tile.
    let (worst, w, scale) = worst_grid_fill(Route::Albums, "albums-grid", "album-", &[1.0, 2.0]);
    assert!(
        worst <= 1.0,
        "albums grid fills within 1 pt everywhere; worst empty column {worst:.1} pt at window {w:.0}, scale {scale}"
    );
}

/// The Artists grid shares the same flex card (`media_card`), so one representative
/// scale confirms its grid path fills identically.
#[test]
fn the_artists_grid_fills_the_width() {
    let _locale = crate::config::use_test_locale("en");
    let (worst, w, scale) = worst_grid_fill(Route::Artists, "artists-grid", "artist-", &[1.25]);
    assert!(
        worst <= 1.0,
        "artists grid fills within 1 pt; worst empty column {worst:.1} pt at window {w:.0}, scale {scale}"
    );
}

/// End-to-end through the real render: flipping the Album-year toggle relabels
/// the displayed year on the Albums grid. A reissue album (original 1973,
/// release 2015) shows the 1973 original year under Original and the 2015
/// release year under Release, with no leftover from the other source. Drives
/// the live `State.album_year` -> `view` -> `album_subtitle` path, the
/// user-facing effect of the setting.
#[test]
fn album_year_toggle_relabels_the_displayed_year_on_the_albums_grid() {
    let _locale = crate::config::use_test_locale("en");
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    s.route = Route::Albums;
    s.album_year = config::AlbumYearSource::Original;
    s.library = vec![soul_player_host::TrackView {
        id: 1,
        title: Some("T".into()),
        artist: Some("Pink Floyd".into()),
        album: Some("Dark Side".into()),
        genre: Some("Rock".into()),
        duration_secs: 1.0,
        remote_source: None,
        original_date: 1973u32 << 9,
        release_date: 2015u32 << 9,
        loudness: None,
        format: None,
        album_key: crate::views::albums::test_album_key(Some("Dark Side")),
        ..Default::default()
    }];
    let env = Env {
        system_dark: true,
        scale: 1.0,
    };
    let mut rt = Runtime::new(s, view, (1200.0, 800.0), env);
    rt.frame(0.0);
    rt.frame(0.0);
    // The only years rendered are the album-card subtitle, so a bare-year
    // substring is an unambiguous probe for "which year is shown".
    let shows = |rt: &Runtime<State>, year: &str| {
        rt.elements()
            .into_iter()
            .any(|e| e.text.as_deref().is_some_and(|t| t.contains(year)))
    };
    assert!(
        shows(&rt, "1973"),
        "Original source shows the 1973 original year"
    );
    assert!(
        !shows(&rt, "2015"),
        "the release year is not shown under Original"
    );

    rt.update(|st: &mut State, _tx: &mut Tx| st.album_year = config::AlbumYearSource::Release);
    rt.frame(0.0);
    assert!(
        shows(&rt, "2015"),
        "flipping to Release relabels to the 2015 release year"
    );
    assert!(
        !shows(&rt, "1973"),
        "no leftover of the original year under Release"
    );
}

/// Tab forward until the element keyed `key` is focused, up to `max` presses.
fn tab_to(rt: &mut Runtime<State>, target: &str, max: usize) -> bool {
    for _ in 0..max {
        if focused_key(rt).as_deref() == Some(target) {
            return true;
        }
        key(rt, Key::Tab);
    }
    focused_key(rt).as_deref() == Some(target)
}

/// Tabbing through a surface visits controls in reading order: top-to-bottom
/// within a column, and columns left-to-right. The app is multi-pane (sidebar,
/// then content, Settings adds its category rail), so finishing one column and
/// dropping to the TOP of the next pane to the right is in-order; what must never
/// happen is focus jumping UP within the same (or a leftward) column, a control
/// wired far from its visual place.
#[test]
fn focus_order_follows_reading_order() {
    const ROW_TOL: f32 = 36.0; // ~one row; same-row jitter stays "not above".
    const COL_TOL: f32 = 120.0; // a step this far right is a new pane, which may reset y.
    for (name, scene) in [
        ("home", scene_home as fn(&mut State)),
        ("settings-audio", scene_settings_audio),
    ] {
        let mut rt = a11y_surface(scene);
        rt.on_key = Some(handle_key);
        let mut prev: Option<[f32; 4]> = None;
        let mut seen = std::collections::HashSet::new();
        for _ in 0..60 {
            key(&mut rt, Key::Tab);
            let Some(k) = focused_key(&rt) else { continue };
            if !seen.insert(k.clone()) {
                break; // wrapped around the focus ring
            }
            let r = el_info(&rt, &k).rect;
            if let Some(p) = prev {
                // In order if it is not above the previous control, or it has
                // clearly moved into a pane to the right (where y may reset).
                let in_reading_order = r[1] >= p[1] - ROW_TOL || r[0] >= p[0] + COL_TOL;
                assert!(
                    in_reading_order,
                    "[{name}] focus jumped backward to {k} at {r:?} (prev {p:?})"
                );
            }
            prev = Some(r);
        }
        assert!(prev.is_some(), "[{name}] Tab reached at least one control");
    }
}

/// Overlays are operable from the keyboard: Escape dismisses them, and while a
/// modal is open the page behind it is inert (so Tab can't leak behind it). The
/// language dropdown is deliberately non-modal, so for it we instead check its
/// options are focusable + labelled and that Escape closes it.
#[test]
fn dialogs_are_keyboard_operable() {
    for (name, scene, dialog_key) in [
        (
            "organize-confirm",
            scene_organize_confirm as fn(&mut State),
            "organize-confirm",
        ),
        ("crash-dialog", scene_crash_dialog, "crash-dialog"),
        ("move-dialog", scene_move_dialog, "move-dialog"),
        ("rosetta-dialog", scene_rosetta_dialog, "rosetta-dialog"),
        (
            "uninstall-dialog",
            scene_uninstall_dialog,
            "uninstall-dialog",
        ),
        (
            "add-source-open",
            scene_add_source_open,
            "add-source-opt-local",
        ),
        (
            "add-to-playlist-open",
            scene_add_to_playlist_open,
            "add-to-playlist-done",
        ),
    ] {
        let mut rt = a11y_surface(scene);
        rt.on_key = Some(handle_key);
        assert!(rt.find(dialog_key).is_some(), "[{name}] dialog is open");
        // A background control is not actionable while the dialog is up.
        let bg_leaks = rt
            .elements()
            .into_iter()
            .any(|e| e.key.as_deref() == Some("play-pause") && actionable(&e));
        assert!(
            !bg_leaks,
            "[{name}] the background stays inert behind the dialog"
        );
        key(&mut rt, Key::Escape);
        assert!(
            rt.find(dialog_key).is_none(),
            "[{name}] Escape closes the dialog"
        );
    }

    // The language dropdown (non-modal, keyed "lang-picker").
    let mut rt = a11y_surface(scene_settings_lang_open);
    rt.on_key = Some(handle_key);
    let items: Vec<_> = rt
        .elements()
        .into_iter()
        .filter(|e| {
            e.role == "option"
                && e.key
                    .as_deref()
                    .is_some_and(|k| k.starts_with("lang-picker-opt-"))
        })
        .collect();
    assert!(
        items.iter().any(|e| e.focusable),
        "the language dropdown has focusable options"
    );
    for e in &items {
        assert!(a11y_name(e).is_some(), "{:?} is labelled", e.key);
    }
    key(&mut rt, Key::Escape);
    assert!(
        rt.state.open_dropdown.is_none(),
        "Escape closes the dropdown"
    );
}

/// Keyboard reaches the primary nav and Space activates it: a nav item is a
/// labeled, focusable button; Tab lands on it; Space routes to its page
/// (without the Space=play shortcut swallowing the activation).
#[test]
fn keyboard_reaches_and_activates_the_primary_nav() {
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    s.nav_hidden = Vec::new();
    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.on_key = Some(handle_key);
    rt.frame(0.0);
    let nav = el_info(&rt, "nav-albums");
    assert!(nav.focusable, "the nav item is keyboard-focusable");
    assert_eq!(nav.role, "button", "and exposes a button role");
    assert!(
        nav.label.as_deref().is_some_and(|l| !l.is_empty()),
        "and carries an accessible label"
    );
    assert!(
        tab_to(&mut rt, "nav-albums", 25),
        "Tab reaches the Albums nav item"
    );
    key(&mut rt, Key::Text(" ".into()));
    assert!(
        matches!(rt.state.route, Route::Albums),
        "Space activates the focused nav item (not the play shortcut)"
    );
}

/// The track list is an accessible list of focusable rows: the container
/// carries the `list` role (so assistive tech announces it as a list), each
/// row is a focusable button, Tab reaches a row, and Space plays it.
#[test]
fn the_track_list_is_an_accessible_list_of_focusable_rows() {
    let mut s = State::new(PlayerHandle::recording());
    s.sidebar_collapsed = false;
    s.nav_hidden = Vec::new();
    s.library = vec![
        album_track(1, "A"),
        album_track(2, "B"),
        album_track(3, "C"),
    ];
    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.on_key = Some(handle_key);
    rt.frame(0.0);
    assert_eq!(
        el_info(&rt, "tracks-rows").role,
        "list",
        "the (virtualized) track list is a list group for assistive tech"
    );
    let first = el_info(&rt, "track-1");
    assert!(first.focusable, "each track row is keyboard-focusable");
    assert_eq!(first.role, "button");
    assert!(
        first.label.as_deref().is_some_and(|l| !l.is_empty()),
        "and carries an accessible name"
    );
    assert!(tab_to(&mut rt, "track-1", 30), "Tab reaches a track row");
    key(&mut rt, Key::Text(" ".into()));
    assert_eq!(
        rt.state.host.recorded_commands().last(),
        Some(&Command::PlayContext {
            ids: vec![1, 2, 3],
            start: 0
        }),
        "Space plays the focused track"
    );
}

/// Controls that are focusable/role-bearing but legitimately carry no accessible
/// name. (surface, element key, why). This allow-list is the ONLY suppression,
/// every entry must be justified. Start empty; add only with a documented reason.
const A11Y_ALLOWLIST: &[(&str, &str, &str)] = &[];

/// Roles denoting an interactive control, which therefore require an accessible name.
fn interactive_role(role: &str) -> bool {
    // `option` is the themed dropdown's item role (see `views/dropdown.rs`).
    // `switch` is the ARIA toggle-switch role (see `shuffle_button` in
    // `views/player.rs`), correctly distinct from `checkbox`.
    matches!(
        role,
        "button"
            | "link"
            | "checkbox"
            | "slider"
            | "menuitem"
            | "tab"
            | "textbox"
            | "option"
            | "switch"
    )
}

/// An element the user can operate right now: focusable or interactive-roled, and
/// actually present (not inert, not transparent). `elements()` includes opacity-0
/// nodes and `inert` ones, so both are filtered here.
fn actionable(e: &rune::ElementInfo) -> bool {
    (e.focusable || interactive_role(e.role)) && !e.inert && e.opacity > 0.01
}

/// The accessible name: the explicit label, else the visible text (a track row
/// names itself by its text). Whitespace-only counts as empty.
fn a11y_name(e: &rune::ElementInfo) -> Option<String> {
    e.label
        .clone()
        .or_else(|| e.text.clone())
        .filter(|s| !s.trim().is_empty())
}

/// A fully-populated base state so controls (now-playing, track rows, transport)
/// actually render on every surface.
fn a11y_base() -> State {
    let mut s = State::new(PlayerHandle::recording());
    s.sidebar_collapsed = false;
    s.nav_hidden = Vec::new();
    s.library = vec![album_track(1, "Aria"), album_track(2, "Bolero")];
    s.now_playing_id = Some(1);
    s.playing = true;
    s
}

/// The surfaces the a11y sweep audits: each a scene fn applied over `a11y_base`.
#[allow(clippy::type_complexity)]
const A11Y_SURFACES: &[(&str, fn(&mut State))] = &[
    ("home", scene_home),
    ("now-playing", scene_now_playing),
    ("albums", scene_albums),
    ("album-detail", scene_album_detail),
    ("cover-viewer", scene_cover_viewer),
    ("artists", scene_artists),
    ("artist-detail", scene_artist_detail),
    ("genres", scene_genres),
    ("metadata", scene_metadata),
    ("queue", scene_queue),
    ("collapsed", scene_collapsed),
    ("mobile-content", scene_mobile_content),
    ("settings-music", scene_settings_music),
    ("settings-music-scanning", scene_settings_music_scanning),
    ("settings-keyboard", scene_settings_keyboard),
    ("settings-audio", scene_settings_audio),
    ("settings-audio-eq", scene_settings_audio_eq),
    ("settings-appearance", scene_settings_appearance),
    ("settings-theme-editor", scene_settings_theme_editor),
    ("settings-theme-picker", scene_settings_theme_picker),
    ("settings-about", scene_settings_about),
    ("settings-lang-open", scene_settings_lang_open),
    ("add-source-open", scene_add_source_open),
    ("track-menu", scene_track_menu),
    ("organize-confirm", scene_organize_confirm),
    ("signal-path-open", scene_signal_path_open),
    ("crash-dialog", scene_crash_dialog),
    ("toasts", scene_toasts),
    ("move-dialog", scene_move_dialog),
    ("rosetta-dialog", scene_rosetta_dialog),
    ("uninstall-dialog", scene_uninstall_dialog),
    ("playlists", scene_playlists),
    ("new-playlist", scene_new_playlist),
    ("playlist-detail", scene_playlist_detail),
    ("playlist-edit", scene_playlist_edit),
    ("add-to-playlist-open", scene_add_to_playlist_open),
    ("artwork-crop", scene_artwork_crop),
    ("artwork-edit", scene_artwork_edit),
    ("remote-health-open", scene_remote_health_open),
];

/// Render one a11y surface headlessly.
fn a11y_surface(scene: fn(&mut State)) -> Runtime<State> {
    let mut s = a11y_base();
    scene(&mut s);
    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    rt
}

/// Every actionable control, on every surface, exposes an accessible name and a
/// valid interactive role. A dropped `.label()`/`.role()`/`.focusable()` fails here.
#[test]
fn all_actionable_controls_are_labelled() {
    let mut violations: Vec<String> = Vec::new();
    for (name, scene) in A11Y_SURFACES {
        let rt = a11y_surface(*scene);
        for e in rt.elements() {
            if !actionable(&e) {
                continue;
            }
            let key = e.key.as_deref().unwrap_or("<no key>");
            if A11Y_ALLOWLIST
                .iter()
                .any(|(s, k, _)| s == name && *k == key)
            {
                continue;
            }
            if !interactive_role(e.role) {
                violations.push(format!(
                    "[{name}] {key}: focusable but role={:?} is not interactive",
                    e.role
                ));
            }
            if a11y_name(&e).is_none() {
                violations.push(format!(
                    "[{name}] {key}: role={:?} has no accessible name",
                    e.role
                ));
            }
        }
    }
    assert!(
        violations.is_empty(),
        "[ADR 0012: docs/adr/0012-controls-are-labelled.md] a11y sweep found {} \
         unlabelled/mis-roled controls:\n{}",
        violations.len(),
        violations.join("\n")
    );
}

/// `finish_apply` with a successful report records it for the in-view result
/// panel, clears the in-flight flag, and raises the "applied" toast notice; a
/// hard error clears the report and leaves a failure notice.
#[test]
fn finish_apply_records_the_report_and_clears_the_busy_flag() {
    use crate::metadata_manager::ApplyNotice;

    let mut s = State::new(PlayerHandle::offline());
    s.metadata_mgr.applying = true; // a batch was "in flight"
    let report = WriteReport {
        applied: 2,
        failed: vec![(7, "locked".to_string())],
    };
    finish_apply(&mut s, Ok(report), &[]);
    assert!(!s.metadata_mgr.applying, "the busy flag is cleared");
    let stored = s
        .metadata_mgr
        .last_report
        .as_ref()
        .expect("the report is stored for the result panel");
    assert_eq!(stored.applied, 2);
    assert_eq!(stored.failed.len(), 1);
    assert_eq!(
        s.metadata_mgr.apply_notice,
        Some(ApplyNotice::Applied {
            applied: 2,
            failed: 1
        }),
    );

    // A hard error clears the report and leaves a failure notice.
    s.metadata_mgr.applying = true;
    finish_apply(&mut s, Err(std::io::Error::other("disk full")), &[]);
    assert!(!s.metadata_mgr.applying);
    assert!(
        s.metadata_mgr.last_report.is_none(),
        "an error leaves no report"
    );
    assert!(matches!(
        s.metadata_mgr.apply_notice,
        Some(ApplyNotice::Failed(_))
    ));
}

/// A partial failure (or a mid-batch cancel) must NOT wipe pending manual edits: the
/// report exposes failed keys but not applied keys, so every edit is kept for a retry
/// rather than silently lost. A fully-clean, non-cancelled report clears them as before.
#[test]
fn finish_apply_keeps_edits_on_failure_or_cancel_and_clears_on_clean_success() {
    use crate::metadata_manager::UiField;
    let mut s = State::new(PlayerHandle::offline());
    s.metadata_mgr
        .set_manual(1, UiField::Title, "Edited".into());

    // A report with a failed track: the pending edit survives for a retry.
    finish_apply(
        &mut s,
        Ok(WriteReport {
            applied: 1,
            failed: vec![(2, "locked".to_string())],
        }),
        &[(1, UiField::Title)],
    );
    assert_eq!(
        s.metadata_mgr.manual_value(1, UiField::Title),
        Some("Edited"),
        "a partial failure keeps the pending edits"
    );

    // A fully-clean, non-cancelled report clears them.
    finish_apply(
        &mut s,
        Ok(WriteReport {
            applied: 1,
            failed: vec![],
        }),
        &[(1, UiField::Title)],
    );
    assert_eq!(
        s.metadata_mgr.manual_value(1, UiField::Title),
        None,
        "a fully-applied batch clears the pending edits"
    );

    // A cancelled batch (cancel flag set) keeps edits even with no failures.
    s.metadata_mgr
        .set_manual(1, UiField::Title, "Edited2".into());
    s.metadata_cancel
        .store(true, std::sync::atomic::Ordering::Relaxed);
    finish_apply(
        &mut s,
        Ok(WriteReport {
            applied: 0,
            failed: vec![],
        }),
        &[(1, UiField::Title)],
    );
    assert_eq!(
        s.metadata_mgr.manual_value(1, UiField::Title),
        Some("Edited2"),
        "a cancelled batch keeps edits (the unwritten tracks are not lost)"
    );
}

/// Finding 2 regression: an edit made WHILE an apply is in flight (not in the batch)
/// must survive finish_apply, which clears only the pairs the batch actually wrote.
#[test]
fn finish_apply_keeps_edits_made_after_the_apply_started() {
    use crate::metadata_manager::UiField;
    let mut s = State::new(PlayerHandle::offline());
    // The batch wrote (1, Title). While it ran, the user edited (2, Artist).
    s.metadata_mgr
        .set_manual(1, UiField::Title, "Written".into());
    s.metadata_mgr
        .set_manual(2, UiField::Artist, "In progress".into());
    finish_apply(
        &mut s,
        Ok(WriteReport {
            applied: 1,
            failed: vec![],
        }),
        &[(1, UiField::Title)],
    );
    assert_eq!(
        s.metadata_mgr.manual_value(1, UiField::Title),
        None,
        "the written edit is cleared"
    );
    assert_eq!(
        s.metadata_mgr.manual_value(2, UiField::Artist),
        Some("In progress"),
        "the edit made during the apply survives"
    );
}

/// Applying with a destructive destination (Embed) opens the "write to your
/// files" confirm instead of writing; the reversible Overlay applies with none.
#[test]
fn embed_destination_requires_a_confirm_before_writing() {
    let track = || TrackView {
        audio_key: 1,
        title: Some("Guess".into()),
        artist: Some(std::sync::Arc::from("An Artist")),
        album: Some(std::sync::Arc::from("An Album")),
        inferred: soul_player_host::field_bits::TITLE,
        confidence: 0,
        ..Default::default()
    };

    // Embed: Apply opens the confirm and writes nothing yet.
    let mut s = State::new(PlayerHandle::offline());
    s.library = vec![track()];
    s.metadata_mgr.rebuild(&s.library);
    s.metadata_mgr.accept_all();
    s.metadata_mgr.dest = MetaDest::Embed;
    request_metadata_apply(&mut s);
    assert!(
        s.metadata_mgr.confirm_embed,
        "Embed opens the confirm first"
    );
    assert!(!s.metadata_mgr.applying, "nothing is in flight yet");
    assert!(
        s.metadata_mgr.last_report.is_none(),
        "nothing is written before confirming"
    );

    // Cancelling closes it without writing.
    cancel_metadata_apply(&mut s);
    assert!(!s.metadata_mgr.confirm_embed);
    assert!(s.metadata_mgr.last_report.is_none());

    // Overlay is reversible, so Apply runs without ever opening the confirm.
    let mut s2 = State::new(PlayerHandle::offline());
    s2.library = vec![track()];
    s2.metadata_mgr.rebuild(&s2.library);
    s2.metadata_mgr.accept_all();
    s2.metadata_mgr.dest = MetaDest::Overlay;
    request_metadata_apply(&mut s2);
    assert!(!s2.metadata_mgr.confirm_embed, "Overlay needs no confirm");
}

#[test]
fn the_new_a11y_scenes_render_their_surface() {
    // Appearance tab shows its category rail.
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    scene_settings_appearance(&mut s);
    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    assert!(
        rt.find("cat-appearance").is_some(),
        "appearance scene shows the settings rail"
    );

    // Add-source menu open.
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    scene_add_source_open(&mut s);
    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    assert!(
        rt.find("add-source-opt-local").is_some(),
        "add-source menu is open"
    );

    // Crash dialog.
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    scene_crash_dialog(&mut s);
    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    assert!(rt.find("crash-dialog").is_some(), "crash dialog is shown");

    // Playlists grid page.
    let mut rt = a11y_surface(scene_playlists);
    assert!(
        rt.find("playlist-card-0").is_some(),
        "playlists page shows playlist cards"
    );
    // The inline new-playlist field is revealed by the top bar's button.
    click_key(&mut rt, "playlists-new");
    rt.frame(0.0);
    assert!(
        rt.find("playlist-new-input").is_some(),
        "and the inline new-playlist field after pressing New"
    );

    // Playlist detail page.
    let rt = a11y_surface(scene_playlist_detail);
    assert!(
        rt.find("playlist-rename").is_some(),
        "playlist detail shows its hero controls"
    );
    assert!(
        rt.find("playlist-grip-0").is_some(),
        "and per-entry reorder grips"
    );

    // Add-to-playlist overlay.
    let rt = a11y_surface(scene_add_to_playlist_open);
    assert!(
        rt.find("add-to-playlist-pick-0").is_some(),
        "add-to-playlist overlay lists playlists to pick"
    );
    assert!(
        rt.find("add-to-playlist-done").is_some(),
        "and a done button"
    );

    // Remote-health popover.
    let rt = a11y_surface(scene_remote_health_open);
    assert!(
        rt.find("remote-health-popover").is_some(),
        "remote-health popover is open over a seeded remote"
    );
}

#[test]
fn a_wide_window_shows_both_panes_side_by_side() {
    let rt = booted(1100.0, 720.0, |_| {});
    assert!(
        rt.find("sidebar").is_some(),
        "desktop keeps the fixed sidebar"
    );
    assert!(
        rt.find("content").is_some(),
        "and the content pane beside it"
    );
    assert!(
        rt.find("sidebar-resize").is_some(),
        "with the resize handle"
    );
    assert!(
        rt.find("mobile-back").is_none(),
        "and no mobile back control in the band on desktop"
    );
}

#[test]
fn clicking_a_manual_queue_row_plays_that_upcoming_slot() {
    let mut rt = Runtime::new(
        recording_queue_state(&[10, 20], &[30, 40]),
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    click(&mut rt, "queue-manual-0"); // first manual row (index 0)
    assert_eq!(
        rt.state.host.recorded_commands(),
        vec![Command::PlayUpcoming(1)],
        "clicking the first manual row plays upcoming slot 1"
    );
}

#[test]
fn clicking_a_context_row_plays_its_merged_upcoming_slot() {
    let mut rt = Runtime::new(
        recording_queue_state(&[10, 20], &[30, 40]),
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    // The first context row is the 3rd upcoming (2 manual rows precede it):
    // k = 3, and rows are keyed by that position.
    click(&mut rt, "queue-context-3");
    assert_eq!(
        rt.state.host.recorded_commands(),
        vec![Command::PlayUpcoming(3)],
        "a context row plays its merged upcoming slot, after the manual band"
    );
}

#[test]
fn the_remove_button_removes_that_manual_index() {
    let mut rt = Runtime::new(
        recording_queue_state(&[10, 20, 30], &[]),
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    click(&mut rt, "remove-1"); // manual index 1
    assert_eq!(
        rt.state.host.recorded_commands(),
        vec![Command::RemoveFromQueue(1)],
        "the ✕ removes that manual-queue index (not the clicked id)"
    );
}

#[test]
fn clear_empties_the_manual_queue() {
    let mut rt = Runtime::new(
        recording_queue_state(&[10, 20], &[30]),
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    click(&mut rt, "clear-queue");
    assert_eq!(
        rt.state.host.recorded_commands(),
        vec![Command::ClearQueue],
        "Clear empties the manual queue"
    );
}

#[test]
fn dragging_a_manual_row_dispatches_a_move_command_on_release() {
    use crate::views::queue::QUEUE_ROW_H;
    let mut rt = Runtime::new(
        recording_queue_state(&[10, 20, 30], &[]),
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    // The list reads bottom-up (index 0 at the bottom), so moving row 0 to
    // index 1 means dragging it UP exactly one row. Release.
    let (gx, gy) = rt.find("grip-0").expect("manual row grip");
    rt.pointer_move(gx, gy);
    rt.pointer_down(gx, gy);
    rt.pointer_move(gx, gy - QUEUE_ROW_H);
    rt.frame(0.0);
    rt.pointer_up(gx, gy - QUEUE_ROW_H);
    rt.frame(0.0);
    assert_eq!(
        rt.state.host.recorded_commands(),
        vec![Command::MoveInQueue { from: 0, to: 1 }],
        "releasing the drag commits a MoveInQueue for the dragged row"
    );
}

/// Pressing Escape mid-drag CANCELS a queue reorder rather than committing it: Rune
/// delivers `Phase::Up { cancelled: true }`, and the handler must abort, not move.
#[test]
fn escape_mid_drag_cancels_a_queue_reorder_instead_of_committing() {
    use crate::views::queue::QUEUE_ROW_H;
    let mut rt = Runtime::new(
        recording_queue_state(&[10, 20, 30], &[]),
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    let (gx, gy) = rt.find("grip-0").expect("manual row grip");
    rt.pointer_move(gx, gy);
    rt.pointer_down(gx, gy);
    rt.pointer_move(gx, gy - QUEUE_ROW_H);
    rt.frame(0.0);
    assert!(rt.state.queue_drag.is_some(), "the drag is in progress");

    // Escape cancels the in-flight gesture.
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    rt.frame(0.0);

    assert_eq!(
        rt.state.queue_drag, None,
        "the cancelled gesture ends the drag"
    );
    assert!(
        rt.state.host.recorded_commands().is_empty(),
        "a cancelled reorder must NOT dispatch a MoveInQueue"
    );
}

/// Dragging a track that appears twice in the manual queue moves the row the
/// user actually grabbed, not the first copy. Rows and grips are keyed by
/// position, and the drag reads the row's own index, so grabbing the second
/// copy (index 2, drawn at the TOP of the bottom-up list) and nudging it DOWN
/// one row commits a move FROM index 2, not index 0 (where a search-by-track-id
/// would land).
#[test]
fn dragging_a_repeated_manual_track_moves_the_grabbed_row() {
    use crate::views::queue::QUEUE_ROW_H;
    let mut rt = Runtime::new(
        recording_queue_state(&[10, 20, 10], &[]), // id 10 at index 0 AND index 2
        view,
        (1100.0, 720.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.frame(0.0);
    // Grab the SECOND copy (index 2, at the top) by its position-keyed grip, drag
    // DOWN one row (→ index 1 in the bottom-up list).
    let (gx, gy) = rt.find("grip-2").expect("the third manual row's grip");
    rt.pointer_move(gx, gy);
    rt.pointer_down(gx, gy);
    rt.pointer_move(gx, gy + QUEUE_ROW_H);
    rt.frame(0.0);
    rt.pointer_up(gx, gy + QUEUE_ROW_H);
    rt.frame(0.0);
    assert_eq!(
        rt.state.host.recorded_commands(),
        vec![Command::MoveInQueue { from: 2, to: 1 }],
        "the grabbed row (index 2) moves, not the first copy of the same track"
    );
}

/// Drag-reorder, driven through the real pointer: pressing a manual row's grip
/// picks it up, dragging down past a row height advances the drop target and
/// shows the drop indicator, and releasing ends the gesture (committing the
/// move). The same `Runtime` + `pointer_*` harness the sidebar resize uses.
#[test]
fn dragging_a_queue_row_shows_a_drop_target_then_commits_on_release() {
    use crate::views::queue::QUEUE_ROW_H;
    let host = PlayerHandle::offline();
    host.open_folder(&testdata_dir()).expect("scan testdata");
    let mut s = State::new(host);
    s.sidebar_collapsed = false;
    let ids: Vec<u32> = s.library.iter().take(6).map(|t| t.id).collect();
    assert!(ids.len() >= 6, "testdata has enough tracks");
    s.now_playing_id = Some(ids[0]);
    s.up_next = ids[1..4].to_vec(); // 3 manual rows at indices 0, 1, 2
    s.context_ids = ids[4..].to_vec();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);

    // Press the first manual row's grip (index 0, at the bottom) and drag it UP
    // ~1.5 rows (the list reads bottom-up, so up = toward later slots).
    let (gx, gy) = rt
        .find("grip-0")
        .expect("the first manual row has a drag grip");
    rt.pointer_move(gx, gy);
    rt.pointer_down(gx, gy);
    rt.pointer_move(gx, gy - QUEUE_ROW_H * 1.5);
    rt.frame(0.0);
    assert_eq!(
        rt.state.queue_drag.map(|(from, _)| from),
        Some(0),
        "pressing a grip picks up that row"
    );
    assert!(
        rt.state.queue_drag.map_or(0, |(_, to)| to) >= 1,
        "dragging up advances the drop target"
    );
    assert!(
        rt.find("drop-line").is_some(),
        "a drop indicator shows while dragging"
    );

    // Release ends the gesture and clears the transient drag state.
    rt.pointer_up(gx, gy - QUEUE_ROW_H * 1.5);
    rt.frame(0.0);
    assert_eq!(rt.state.queue_drag, None, "releasing ends the drag");
    assert!(
        rt.find("drop-line").is_none(),
        "the drop indicator is gone once released"
    );
}

/// The rail is memoized: a steady playback tick (the view re-running ~8x/sec with the queue
/// unchanged) must reuse every mounted row and rebuild NONE of them. This is the "queue feels
/// laggy on every tick" regression the virtualize+memo change fixes; the probe counts real
/// `context_row`/`manual_row` builds (each a `memo` miss).
#[test]
fn a_steady_playback_tick_rebuilds_no_queue_rows() {
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    s.library = synth_tracks(300);
    s.now_playing_id = Some(0);
    s.up_next = (1..6).collect();
    s.context_ids = (6..80).collect();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    rt.frame(1.0); // settle the virtual window
    crate::views::queue::reset_row_builds();
    // Several steady ticks: re-run the view with the queue unchanged.
    for t in 2..7 {
        rt.invalidate();
        rt.frame(f64::from(t));
    }
    assert_eq!(
        crate::views::queue::row_builds(),
        0,
        "a steady tick reused every mounted queue row (the rail's memo held)"
    );
}

/// A cover that decodes AFTER a row was built must still stream into the row, even though the
/// row is memoized and a `MediaFrame` is a snapshot: the media generation bumps when a tier
/// lands and the row's `memo` version folds it in, so the row rebuilds to the new tier (and
/// then holds again once nothing more decodes).
#[test]
fn a_landed_cover_rebuilds_the_memoized_rows_then_holds() {
    let mut s = State::new(PlayerHandle::offline());
    s.sidebar_collapsed = false;
    s.library = synth_tracks(20);
    s.now_playing_id = Some(0);
    s.context_ids = (0..4).collect();
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    rt.frame(1.0);
    crate::views::queue::reset_row_builds();
    // A cover landing bumps the generation (driven deterministically, no decode-pool race).
    rt.update(|s: &mut State, _tx: &mut Tx| s.media.bump_generation_for_test());
    rt.frame(2.0);
    assert!(
        crate::views::queue::row_builds() > 0,
        "a generation bump (a cover landed) rebuilds the memoized rows so the new tier streams in"
    );
    // No further bump: steady ticks rebuild nothing again.
    crate::views::queue::reset_row_builds();
    rt.invalidate();
    rt.frame(3.0);
    rt.invalidate();
    rt.frame(4.0);
    assert_eq!(
        crate::views::queue::row_builds(),
        0,
        "with the generation stable again, a steady tick rebuilds no rows"
    );
}

/// A short queue still hugs the BOTTOM of the rail (against the now-playing panel), not the
/// top: the flex spacer that pushes it down now lives above the virtualized growth stack
/// inside the scroll. Behaviour-identical to the old banded rail.
#[test]
fn a_short_queue_hugs_the_bottom_of_the_rail() {
    let host = PlayerHandle::offline();
    host.open_folder(&testdata_dir()).expect("scan testdata");
    let mut s = State::new(host);
    s.sidebar_collapsed = false;
    let ids: Vec<u32> = s.library.iter().take(4).map(|t| t.id).collect();
    assert!(ids.len() >= 4, "testdata has enough tracks");
    s.now_playing_id = Some(ids[0]);
    s.up_next = ids[1..2].to_vec(); // one manual row
    s.context_ids = ids[2..].to_vec(); // two context rows
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    // A tall window so the rail dwarfs the short queue and the spacer is clearly non-zero.
    let mut rt = Runtime::new(s, view, (1100.0, 900.0), env);
    rt.frame(0.0);
    rt.frame(1.0);
    let vp = rt
        .presented("queue-content")
        .expect("the queue viewport renders")
        .0;
    // The soonest manual row (queue-manual-0) sits at the very bottom, against now playing.
    let soonest = rt
        .presented("queue-manual-0")
        .expect("the soonest manual row renders")
        .0;
    assert!(
        (vp[1] + vp[3]) - (soonest[1] + soonest[3]) < 24.0,
        "the soonest row hugs the viewport bottom: row ends {}, viewport ends {}",
        soonest[1] + soonest[3],
        vp[1] + vp[3]
    );
    // And the short queue is pushed DOWN, not floating at the top: its top (the context
    // header) starts well below the viewport top.
    let header = rt
        .presented("queue-next-from")
        .expect("the context header renders")
        .0;
    assert!(
        header[1] > vp[1] + 24.0,
        "a short queue is pushed to the bottom, not left at the top: header top {}, viewport top {}",
        header[1],
        vp[1]
    );
}

/// `/` on the Library route enters search mode; typing builds the query,
/// Backspace edits it, Esc clears + exits.
#[test]
fn tracks_search_uses_the_shared_live_search_box() {
    let host = PlayerHandle::offline();
    host.open_folder(&testdata_dir()).expect("scan testdata");
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut s = State::new(host);
    s.route = Route::Library;
    let mut rt = Runtime::new(s, view, (1100.0, 720.0), env);
    rt.frame(0.0);
    // The Tracks filter is the SAME live `search_box` the other browse pages use
    // (keyed `tracks-search`), not a bespoke click-to-type button.
    assert!(
        rt.find("tracks-search").is_some(),
        "the Tracks search is the shared live search box"
    );
    // And it drives the same filter: a no-match query shows the empty state.
    rt.update(|st: &mut State, _tx: &mut Tx| {
        st.library_search = rune::TextEdit::new("zzz-no-such-track-zzz");
    });
    rt.frame(0.0);
    assert!(
        rt.find("no-matches").is_some(),
        "typing into it filters the list (library_search drives the filter)"
    );
}

/// End to end: `AppSpec::on_key`'s Space shortcut (set on the `Runtime`
/// directly here, `crates/rune/src/tooling.rs` copies
/// `AppSpec::on_key` into exactly this field) reaches the real backend
/// via `Command::TogglePlay`, and the resulting `Tick` flips
/// `State::playing`, not merely that `handle_key` returns `true`.
/// Since the actor's events arrive off a real pump thread
/// (`soul_player_host::PlayerHandle::subscribe`), this uses the same
/// bounded `subscribe` + `recv_timeout` pattern as that crate's own
/// `subscribe_receives_now_playing_tick` test.
// Ignored in CI: this drives the real actor over NullSink, whose
// instant-drain timing is environment-dependent. On a slow CI runner the
// Space press can land after the 38-track context has already drained, so
// the wait for a paused Tick never resolves and the loop spins forever (it
// hung CI for hours). Runs locally with `cargo test -- --ignored`. A
// deterministic re-enable would pin playback with `Repeat::One` and drain
// the event backlog before pressing Space.
#[test]
#[ignore = "flaky actor-drain timing; can hang on slow CI, run with --ignored"]
fn space_key_toggles_playback_through_the_real_backend() {
    let host = PlayerHandle::offline();
    let (tx, rx) = mpsc::channel::<Event>();
    host.subscribe(move |ev| {
        let _ = tx.send(ev);
    });
    host.open_folder(&testdata_dir()).expect("scan testdata/");

    let mut state = State::new(host);
    let deadline = Duration::from_secs(5);
    while let Ok(ev) = rx.recv_timeout(deadline) {
        state.apply(&ev);
        if state.playing {
            break;
        }
    }
    assert!(state.playing, "open_folder should autoplay track 0");

    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(state, view, (1100.0, 720.0), env);
    rt.on_key = Some(handle_key);
    rt.frame(0.0);
    rt.key(KeyEvent {
        key: Key::Text(" ".into()),
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);

    while let Ok(ev) = rx.recv_timeout(deadline) {
        rt.state.apply(&ev);
        if !rt.state.playing {
            break;
        }
    }
    assert!(!rt.state.playing, "Space should have paused playback");
}

/// The locale guard hands the global locale back as English when it drops,
/// even when the test holding it panicked, so a failing locale test never
/// leaks its language into the rest of the suite.
#[test]
fn the_test_locale_guard_resets_to_english_even_after_a_panic() {
    let failed = std::thread::spawn(|| {
        let _locale = config::use_test_locale("cs");
        panic!("a failing Czech test");
    })
    .join();
    assert!(failed.is_err());
    let _lock = config::locale_test_lock();
    assert_eq!(&*rust_i18n::locale(), "en");
}

/// Building the app state never touches the global locale, so a test that
/// builds a `State` cannot flip the language under a concurrent locale test.
#[test]
fn building_the_state_leaves_the_global_locale_alone() {
    let _locale = config::use_test_locale("cs");
    config::save_locale("de");
    let _s = State::new(PlayerHandle::offline());
    assert_eq!(&*rust_i18n::locale(), "cs");
}

/// Manual empirical diagnostic (not run in CI): point `SOUL_SCAN_PROBE_DIR` at a real music library
/// and this scans it, then for every album with side-image SCANS reports whether each loads, how
/// long the batch takes to decode, and the decoded resolution at the grid-THUMB tier vs the
/// full-screen VIEWER tier, then a WARM re-request (should be a pure cache hit, ~0). A viewer stuck
/// on the thumbnail (the bucket-collision bug) shows up as `thumb == full` dims for a large scan.
/// Run: `SOUL_SCAN_PROBE_DIR=E:/audio-library cargo test --bin soul-audio-player scan_library_probe -- --ignored --nocapture`
#[test]
#[ignore = "manual: set SOUL_SCAN_PROBE_DIR to a real library path"]
fn scan_library_probe() {
    use crate::media::DisplaySize;
    use std::time::{Duration, Instant};

    let Ok(dir) = std::env::var("SOUL_SCAN_PROBE_DIR") else {
        eprintln!("SKIP: set SOUL_SCAN_PROBE_DIR to a library path");
        return;
    };
    let host = PlayerHandle::offline();
    let t0 = Instant::now();
    host.set_sources(&[(std::path::PathBuf::from(&dir), true)])
        .expect("scan the probe library");
    let mut s = State::new(host);
    eprintln!(
        "\nscanned {} tracks from {dir} in {:?}",
        s.library.len(),
        t0.elapsed()
    );
    s.media.wire(std::sync::Arc::new(|| {}));
    s.media.rebind_library(&s.host);

    // Distinct albums, first-seen order, with a readable name from a member track.
    let mut albums: Vec<(soul_player_host::AlbumUidRef, String)> = Vec::new();
    for t in &s.library {
        if let Some(a) = t.album_ref
            && !albums.iter().any(|(x, _)| *x == a)
        {
            let name = t.album.as_deref().unwrap_or("?").to_string();
            albums.push((a, name));
        }
    }

    let thumb = DisplaySize {
        px: 176.0,
        scale: 2.0,
    }; // a grid cell -> Thumb -> bucket 512
    let viewer = DisplaySize {
        px: 2048.0,
        scale: 1.0,
    }; // the full-screen viewer -> Full tier (own bucket after the fix)

    // Drain the EXACT requested tier (`image_pair`'s `sharp`, NOT `image().full`, which stands in
    // with the lower-tier thumb blur-up while the real tier is still decoding), timing request ->
    // full-res-landed. Returns ([w,h], ms), or None on timeout/error.
    // Decode the exact requested tier. Ok(([w,h], ms)) decoded; Err distinguishes a real decode
    // ERROR (core produced a tier but it failed to decode) from a TIMEOUT (never produced a tier).
    let drain_sharp = |s: &State,
                       a: soul_player_host::AlbumUidRef,
                       idx: u32,
                       want: DisplaySize|
     -> Result<([u32; 2], u128), String> {
        let req = crate::media::MediaRequest::Scan {
            source_uid: a.source_uid,
            album_uid: a.album_uid,
            index: idx,
        };
        let t = Instant::now();
        let deadline = t + Duration::from_secs(120);
        loop {
            let (sharp, _) = s.media.image_pair(req.clone(), want);
            if let Some(img) = sharp {
                return match img.wait() {
                    Ok(d) => Ok((d, t.elapsed().as_millis())),
                    Err(e) => Err(format!("DECODE-ERR {e:?}")),
                };
            }
            if Instant::now() > deadline {
                return Err(format!("TIMEOUT {}s", t.elapsed().as_secs()));
            }
            s.media.pump();
            std::thread::sleep(Duration::from_millis(2));
        }
    };

    // Only measure the real galleries (>1 scan), capped so the run stays quick on a huge library.
    let mut rich = 0u32;
    let (mut thumb_ms, mut thumb_px, mut view_ms, mut view_px) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for (a, name) in &albums {
        let Some(model) = s.scan_model(a) else {
            continue;
        };
        if model.items.len() < 2 {
            continue;
        }
        rich += 1;
        if rich > 10 {
            break;
        }
        let mut per: Vec<String> = Vec::new();
        for it in &model.items {
            // THUMB (grid cell) then VIEWER (full-screen), each the real tier.
            let th = drain_sharp(&s, *a, it.index, thumb);
            let vw = drain_sharp(&s, *a, it.index, viewer);
            if let Ok(([tw, th_], tms)) = th {
                thumb_px.push(tw.max(th_));
                thumb_ms.push(tms);
            }
            match vw {
                Ok(([w, h], ms)) => {
                    view_px.push(w.max(h));
                    view_ms.push(ms);
                    per.push(format!("#{} {:?} {w}x{h}/{ms}ms", it.index, it.role));
                }
                Err(e) => per.push(format!("#{} {:?} {e}", it.index, it.role)),
            }
        }
        // Warm re-request of every viewer tier -> pure cache hit.
        let wt = Instant::now();
        for it in &model.items {
            let _ = s.media.image_pair(
                crate::media::MediaRequest::Scan {
                    source_uid: a.source_uid,
                    album_uid: a.album_uid,
                    index: it.index,
                },
                viewer,
            );
        }
        eprintln!(
            "[{name}] {} scans | warm {:?} | viewer tiers: {}",
            model.items.len(),
            wt.elapsed(),
            per.join(", ")
        );
    }
    let stat = |mut v: Vec<u128>| -> (u128, u128) {
        v.sort_unstable();
        (
            v.get(v.len() / 2).copied().unwrap_or(0),
            v.last().copied().unwrap_or(0),
        )
    };
    let statp = |mut v: Vec<u32>| -> (u32, u32) {
        v.sort_unstable();
        (
            v.get(v.len() / 2).copied().unwrap_or(0),
            v.last().copied().unwrap_or(0),
        )
    };
    let (tm_med, tm_max) = stat(thumb_ms);
    let (tp_med, tp_max) = statp(thumb_px);
    let (vm_med, vm_max) = stat(view_ms);
    let (vp_med, vp_max) = statp(view_px);
    eprintln!("\n=== SUMMARY (first {rich} galleries with >1 scan) ===");
    eprintln!(
        "THUMB tier: decode median {tm_med}ms / max {tm_max}ms; resolution median {tp_med}px / max {tp_max}px"
    );
    eprintln!(
        "VIEWER tier: decode median {vm_med}ms / max {vm_max}ms; resolution median {vp_med}px / max {vp_max}px"
    );
}

/// Manual: decode specific image files DIRECTLY through core's `decode_local_image` (no library,
/// no pool, no scan indexing), to isolate whether a huge source image decodes, fails, or is just
/// slow. `None` means core rejected or failed it (size limit / decode error).
/// Run: `SOUL_DECODE_PROBE="C:/a.jpg;C:/b.png" cargo test --bin soul-audio-player decode_image_probe -- --ignored --nocapture`
#[test]
#[ignore = "manual: set SOUL_DECODE_PROBE to ;-separated image paths"]
fn decode_image_probe() {
    use std::time::Instant;
    let Ok(paths) = std::env::var("SOUL_DECODE_PROBE") else {
        eprintln!("SKIP: set SOUL_DECODE_PROBE to ;-separated image paths");
        return;
    };
    for p in paths.split(';').filter(|p| !p.is_empty()) {
        let kb = std::fs::metadata(p).map_or(0, |m| m.len() / 1024);
        let t = Instant::now();
        match soul_player_host::media::decode_local_image(std::path::Path::new(p), 2048) {
            Some(img) => eprintln!(
                "OK {}x{} in {:?}  ({kb} KB)  {p}",
                img.w,
                img.h,
                t.elapsed()
            ),
            None => eprintln!("FAIL->None in {:?}  ({kb} KB)  {p}", t.elapsed()),
        }
    }
}

// --- Listening history: State wiring (Task 6) ---------------------------

fn history_track_ref(uid: u32) -> soul_player_host::TrackRef {
    soul_player_host::TrackRef {
        source_uid: 0x00A1_1CE5_0000_0001,
        uid,
    }
}

fn history_track(id: u32, uid: u32, duration_secs: f64) -> TrackView {
    TrackView {
        id,
        uid: Some(history_track_ref(uid)),
        duration_secs,
        ..Default::default()
    }
}

/// `record_tick` folds the tick stream into the history recorder, finalizing
/// the outgoing track on a track change. Two tracks, A played in full then
/// B starts, must record exactly one qualified (completed) play for A.
#[test]
fn record_tick_logs_a_qualified_play_on_track_change() {
    let _g = crate::config::use_test_config_dir();
    crate::config::save_history_enabled(true);
    let mut s = State::new(PlayerHandle::recording());
    let a_id = 1u32;
    let b_id = 2u32;
    let a_ref = history_track_ref(a_id);
    s.library = vec![
        history_track(a_id, a_id, 200.0),
        history_track(b_id, b_id, 180.0),
    ];
    // Track A playing, sampled to its end.
    s.now_playing_id = Some(a_id);
    s.position_secs = 0.0;
    s.duration_secs = 200.0;
    s.record_tick(Some(a_id), 0.0, 200.0);
    s.record_tick(Some(a_id), 200.0, 200.0);
    // Advance to track B -> finalizes A as a completed play.
    s.record_tick(Some(b_id), 0.0, 180.0);
    assert_eq!(s.history.history().len(), 1);
    assert_eq!(s.history.history().play_count(&a_ref), 1);
}

/// A disabled store ignores ticks entirely: no in-progress entry starts, so
/// even a later track change records nothing.
#[test]
fn record_tick_is_inert_when_history_is_disabled() {
    let _g = crate::config::use_test_config_dir();
    // Default config has history recording off; do not enable it.
    let mut s = State::new(PlayerHandle::recording());
    let a_id = 1u32;
    let b_id = 2u32;
    s.library = vec![
        history_track(a_id, a_id, 200.0),
        history_track(b_id, b_id, 180.0),
    ];
    s.now_playing_id = Some(a_id);
    s.record_tick(Some(a_id), 0.0, 200.0);
    s.record_tick(Some(a_id), 200.0, 200.0);
    s.record_tick(Some(b_id), 0.0, 180.0);
    assert_eq!(s.history.history().len(), 0);
}

#[test]
fn retention_cutoff_maps_tokens() {
    assert_eq!(State::history_retention_cutoff("off", 1_000_000), None);
    assert_eq!(State::history_retention_cutoff("unknown", 1_000_000), None);
    assert_eq!(
        State::history_retention_cutoff("6m", 1_000_000_000),
        Some(1_000_000_000 - 182 * 86_400)
    );
    // 1y ~= 365 days of seconds before now.
    assert_eq!(
        State::history_retention_cutoff("1y", 1_000_000_000),
        Some(1_000_000_000 - 365 * 86_400)
    );
    assert_eq!(
        State::history_retention_cutoff("2y", 1_000_000_000),
        Some(1_000_000_000 - 730 * 86_400)
    );
    // Saturates instead of underflowing when the cutoff would go negative.
    assert_eq!(State::history_retention_cutoff("2y", 10), Some(0));
}

// --- Listening history: State query accessors (Task 7) ------------------

/// Two real, uid-minting fixture tracks scanned via `set_folders` (not the
/// ephemeral single-folder `open_folder`), so each carries a genuine stable
/// `TrackRef` that `host.resolve_persistent` can round-trip. Returns the
/// ready `State` with its scanned `s.library` already populated (`State::new`
/// seeds `library` from `host.views()`).
fn history_query_state(tag: &str) -> State {
    let _g = crate::config::use_test_config_dir();
    crate::config::save_history_enabled(true);
    let dir = e2e_lib_dir(tag);
    test_fixtures::put(
        &dir,
        "A1.flac",
        &test_fixtures::flac_with_comments(&["ARTIST=Aa", "TITLE=A1"]),
    );
    test_fixtures::put(
        &dir,
        "B1.flac",
        &test_fixtures::flac_with_comments(&["ARTIST=Bb", "TITLE=B1"]),
    );
    let host = PlayerHandle::recording();
    host.set_folders(&[dir]).expect("scan the temp library");
    let s = State::new(host);
    assert_eq!(s.library.len(), 2, "both fixtures must scan");
    s
}

fn unresolvable_track_ref() -> soul_audio_history::TrackRef {
    // No scan ever mints this (source_uid, uid) pair, so it never resolves.
    soul_audio_history::TrackRef {
        source_uid: 0xDEAD_BEEF_0000_0000,
        uid: 999_999,
    }
}

fn qualified_play(
    track: soul_audio_history::TrackRef,
    started_at: u64,
    ms_played: u32,
) -> soul_audio_history::PlayEvent {
    soul_audio_history::PlayEvent {
        track,
        started_at,
        ms_played,
        flags: soul_audio_history::PlayFlags(0),
        audio_key: None,
    }
}

/// `recently_played` resolves stored refs to the CURRENT library tracks,
/// newest-first, and silently skips a ref that no longer resolves (not
/// rendered, no panic), as the brief requires.
#[test]
fn recently_played_resolves_refs_to_current_tracks_newest_first() {
    let mut s = history_query_state("history_recent");
    let a = s.library[0].clone();
    let b = s.library[1].clone();
    let a_ref = a.uid.expect("the minted scan gives A a stable ref");
    let b_ref = b.uid.expect("the minted scan gives B a stable ref");

    s.history.record(qualified_play(a_ref, 1_000, 200_000));
    s.history.record(qualified_play(b_ref, 2_000, 180_000));
    // A ref that no longer resolves to any current track: skipped, not rendered.
    s.history
        .record(qualified_play(unresolvable_track_ref(), 3_000, 200_000));

    let recent = s.recently_played(10);
    assert_eq!(
        recent.len(),
        2,
        "the unresolvable ref is skipped, not rendered"
    );
    assert_eq!(recent[0].id, b.id, "newest (B) first");
    assert_eq!(recent[1].id, a.id);
}

/// `top_tracks_recent` ranks by lifetime (`TimeWindow::ALL`) play count and
/// resolves the winning refs to current tracks; an unresolvable top ref is
/// skipped rather than panicking or leaving a hole.
#[test]
fn top_tracks_recent_ranks_by_play_count_and_resolves_refs() {
    let mut s = history_query_state("history_top");
    let a = s.library[0].clone();
    let b = s.library[1].clone();
    let a_ref = a.uid.expect("the minted scan gives A a stable ref");
    let b_ref = b.uid.expect("the minted scan gives B a stable ref");

    // A is played twice, B once, and an unresolvable ref is played three
    // times (would outrank everything if it survived resolution).
    s.history.record(qualified_play(a_ref, 1_000, 100_000));
    s.history.record(qualified_play(a_ref, 2_000, 100_000));
    s.history.record(qualified_play(b_ref, 3_000, 100_000));
    for t in 0..3 {
        s.history
            .record(qualified_play(unresolvable_track_ref(), 4_000 + t, 100_000));
    }

    let top = s.top_tracks_recent(10);
    let ids: Vec<u32> = top.iter().map(|t| t.id).collect();
    assert_eq!(
        ids,
        vec![a.id, b.id],
        "ranked by play count, unresolvable ref excluded"
    );
}

/// `time_capsule` matches plays within `span` days of the given (month, day)
/// across years and resolves them to current tracks; `listening_totals` is a
/// raw aggregate over the whole log (plays, listened ms, distinct tracks),
/// independent of whether a ref still resolves.
#[test]
fn time_capsule_matches_the_date_window_and_totals_aggregate_raw_events() {
    let mut s = history_query_state("history_capsule");
    let a = s.library[0].clone();
    let b = s.library[1].clone();
    let a_ref = a.uid.expect("the minted scan gives A a stable ref");
    let b_ref = b.uid.expect("the minted scan gives B a stable ref");

    // 2021-06-15 12:00:00 UTC.
    const JUN15_2021: u64 = 1_623_758_400;
    const DAY: u64 = 86_400;
    // A: on the day. B: 10 days later, outside a 3-day window. Plus one
    // unresolvable play, also on the day, which must not surface.
    s.history.record(qualified_play(a_ref, JUN15_2021, 200_000));
    s.history
        .record(qualified_play(b_ref, JUN15_2021 + 10 * DAY, 180_000));
    s.history.record(qualified_play(
        unresolvable_track_ref(),
        JUN15_2021 + DAY,
        50_000,
    ));

    let capsule = s.time_capsule(6, 15, 3, 10);
    assert_eq!(
        capsule.iter().map(|t| t.id).collect::<Vec<_>>(),
        vec![a.id],
        "only A falls in the date window and resolves"
    );

    // Totals count every qualified event in the raw log, including the one
    // whose ref no longer resolves to a library track.
    let totals = s.listening_totals();
    assert_eq!(totals.plays, 3);
    assert_eq!(totals.listened_ms, 200_000 + 180_000 + 50_000);
    assert_eq!(totals.distinct_tracks, 3);
}

// --- Radio continuation: the context-end trigger (Task 3) ----------------

/// A headless `Stopped` tick (nothing playing), the shape the backend sends on
/// both a user Stop and a natural queue-end (it collapses the two).
fn stopped_tick() -> soul_player_host::Tick {
    soul_player_host::Tick {
        now_playing_id: None,
        position_secs: 0.0,
        duration_secs: None,
        state: PlayState::Stopped,
        shuffle: false,
        repeat: RepeatMode::Off,
        volume: 1.0,
        muted: false,
        analysis_pending: 0,
    }
}

/// A `Runtime` mid-playback of a two-track context, built from a real scan.
/// Four same-artist library tracks are scanned; the first two are the just-
/// finished context (the radio SEED, fed through the live queue's played-tracks
/// band by `drive_to_context_end`, and so excluded from the batch), leaving the
/// other two as eligible radio candidates. Returns the runtime and the two
/// context ids. Listening history is DELIBERATELY left disabled (the default):
/// the radio seeds from the finished context, not the opt-in history log, so a
/// radio must still start here. The caller already holds `use_test_config_dir`.
fn runtime_playing_a_two_track_context() -> (Runtime<State>, Vec<u32>) {
    let dir = e2e_lib_dir("radio");
    for (i, title) in ["T1", "T2", "T3", "T4"].iter().enumerate() {
        test_fixtures::put(
            &dir,
            &format!("{title}.flac"),
            &test_fixtures::flac_with_comments(&[
                "ARTIST=Radiohead",
                "ALBUM=OK Computer",
                "GENRE=Alt Rock",
                &format!("TITLE={title}"),
                &format!("TRACKNUMBER={}", i + 1),
            ]),
        );
    }
    let host = PlayerHandle::recording();
    host.set_folders(&[dir])
        .expect("scan the temp radio library");
    let mut s = State::new(host);
    assert!(
        !s.history.enabled(),
        "history stays off by default: the radio must not depend on it"
    );
    assert_eq!(s.library.len(), 4, "all four fixtures must scan");
    // The first two tracks are the just-played context (the radio seed).
    let ids = vec![s.library[0].id, s.library[1].id];
    // Playback is live on that context, so a later Stopped tick is the
    // Playing -> Stopped transition the trigger keys on.
    s.playing = true;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let rt = Runtime::new(s, view, (1280.0, 900.0), env);
    (rt, ids)
}

/// Drive the context to its natural end: the last Queue snapshot shows the
/// final track playing with nothing queued after it and the EARLIER tracks in
/// the played-tracks band (`history`, the seed the radio reads), then playback
/// stops. Mirrors the host-event closure (capture `prev_playing` and the
/// now-playing id BEFORE `apply` clears them, then run the trigger), and finally
/// replays the backend's Queue echo of the started radio context so the radio
/// session reflects the now-live batch.
fn drive_to_context_end(rt: &mut Runtime<State>, ids: &[u32]) {
    let len = ids.len() as u32;
    let last = *ids.last().expect("a context has at least one track");
    // The final track is the one playing; everything before it is the played
    // band the backend sends in `QueueState::history` (oldest-first). Nothing is
    // queued ahead of the last track, so the upcoming context is empty.
    rt.state.now_playing_id = Some(last);
    rt.state.apply(&Event::Queue(soul_player_host::QueueState {
        up_next_ids: Vec::new(),
        context_ids: Vec::new(),
        context_pos: len - 1,
        context_len: len,
        history: ids[..ids.len() - 1]
            .iter()
            .enumerate()
            .map(|(i, id)| (*id, i as u32))
            .collect(),
    }));
    let prev_playing = rt.state.playing;
    let prev_now_playing = rt.state.now_playing_id;
    rt.state.apply(&Event::Tick(stopped_tick()));
    rt.state.maybe_start_radio(prev_playing, prev_now_playing);
    // The backend answers a started context with its Queue snapshot. Its
    // `context_ids` is the UPCOMING context: it EXCLUDES the now-playing first
    // track (so it is `batch[1..]`, the realistic projection), may be reordered
    // under shuffle, and is capped at 64. Replay that realistic echo so the
    // `Event::Queue` arm recognises the live context as our radio by MEMBERSHIP.
    if let Some(Command::PlayRadio { ids: batch }) =
        rt.state.host.recorded_commands().last().cloned()
    {
        let blen = batch.len() as u32;
        let projected: Vec<u32> = batch.iter().skip(1).copied().collect();
        rt.state.apply(&Event::Queue(soul_player_host::QueueState {
            up_next_ids: Vec::new(),
            context_ids: projected,
            context_pos: 0,
            context_len: blen,
            history: Vec::new(),
        }));
    }
}

/// A user Stop MID-context: the last Queue snapshot shows an early position
/// (the context is NOT exhausted), then a Stopped tick. The trigger must not
/// fire.
fn stop_on_first_track(rt: &mut Runtime<State>, ids: &[u32]) {
    rt.state.now_playing_id = ids.first().copied();
    rt.state.apply(&Event::Queue(soul_player_host::QueueState {
        up_next_ids: Vec::new(),
        context_ids: ids.to_vec(),
        context_pos: 0,
        context_len: ids.len() as u32,
        history: Vec::new(),
    }));
    let prev_playing = rt.state.playing;
    let prev_now_playing = rt.state.now_playing_id;
    rt.state.apply(&Event::Tick(stopped_tick()));
    rt.state.maybe_start_radio(prev_playing, prev_now_playing);
}

#[test]
fn a_context_ending_naturally_starts_a_radio_when_enabled() {
    let _g = config::use_test_config_dir();
    let (mut rt, ids) = runtime_playing_a_two_track_context();
    rt.state.radio_autoplay = true;
    // Advance to the last track, then let playback stop with the queue exhausted.
    drive_to_context_end(&mut rt, &ids);
    let cmds = rt.state.host.recorded_commands();
    assert!(
        cmds.iter().any(|c| matches!(c, Command::PlayRadio { .. })),
        "a radio is started (PlayRadio, parking the finished album) after the queue ends"
    );
    assert!(
        rt.state.radio_session,
        "the radio session is live after it starts"
    );
}

/// Regression for the two production-only bugs the whole-branch review caught:
///
/// (1) The radio must NOT depend on the opt-in listening history (off by
/// default). `runtime_playing_a_two_track_context` leaves history disabled, so a
/// radio starting here proves the seed is drawn from the just-finished context
/// (the queue's played-tracks band + the last now-playing track), not the empty
/// history log.
///
/// (2) The session must stay live on the backend's REALISTIC echo, whose
/// `context_ids` is the batch MINUS the now-playing first track (`batch[1..]`),
/// not an ordered copy of the full batch. `drive_to_context_end` replays exactly
/// that projection, so the assertion only holds under the membership derivation.
#[test]
fn a_radio_starts_with_history_disabled_from_the_finished_context() {
    let _g = config::use_test_config_dir();
    let (mut rt, ids) = runtime_playing_a_two_track_context();
    assert!(
        !rt.state.history.enabled(),
        "this regression runs with history OFF (the default)"
    );
    rt.state.radio_autoplay = true;
    drive_to_context_end(&mut rt, &ids);
    // A batch was generated purely from the finished context.
    let batch: Vec<u32> = rt
        .state
        .host
        .recorded_commands()
        .iter()
        .rev()
        .find_map(|c| match c {
            Command::PlayRadio { ids } => Some(ids.clone()),
            _ => None,
        })
        .expect("a radio context must start with history disabled");
    assert!(
        batch.len() >= 2,
        "the finished-context seed yields a multi-track batch"
    );
    // The seed tracks (the just-finished context) are excluded from the batch.
    for id in &ids {
        assert!(
            !batch.contains(id),
            "a seed track must not reappear in its own radio batch"
        );
    }
    // The realistic `batch[1..]` echo keeps the session live by membership.
    assert!(
        rt.state.radio_session,
        "the session stays live on the batch-minus-now-playing echo"
    );
}

#[test]
fn a_user_stop_mid_context_starts_no_radio() {
    let _g = config::use_test_config_dir();
    let (mut rt, ids) = runtime_playing_a_two_track_context();
    rt.state.radio_autoplay = true;
    let before = rt.state.host.recorded_commands().len();
    stop_on_first_track(&mut rt, &ids); // queue NOT exhausted
    assert_eq!(
        rt.state.host.recorded_commands().len(),
        before,
        "stopping mid-context issues no radio"
    );
}

#[test]
fn no_radio_when_the_toggle_is_off() {
    let _g = config::use_test_config_dir();
    let (mut rt, ids) = runtime_playing_a_two_track_context();
    rt.state.radio_autoplay = false;
    let before = rt.state.host.recorded_commands().len();
    drive_to_context_end(&mut rt, &ids);
    assert_eq!(rt.state.host.recorded_commands().len(), before);
}

/// Once a radio is live, playing a DIFFERENT context (a foreign album, a
/// playlist) must end the radio session: the session tracks whether the live
/// queue still contains any of the generated tracks, not whether a radio was
/// ever started.
#[test]
fn playing_another_context_clears_the_radio_session() {
    let _g = config::use_test_config_dir();
    let (mut rt, ids) = runtime_playing_a_two_track_context();
    rt.state.radio_autoplay = true;
    drive_to_context_end(&mut rt, &ids);
    assert!(
        rt.state.radio_session,
        "the started radio session must be live first"
    );
    // A foreign album's ids, disjoint from the live radio batch, and nothing
    // playing from the radio: the generated set no longer intersects the queue.
    rt.state.now_playing_id = Some(9_000);
    let foreign_ids = vec![9_001u32, 9_002u32];
    rt.state.apply(&Event::Queue(soul_player_host::QueueState {
        up_next_ids: Vec::new(),
        context_ids: foreign_ids,
        context_pos: 0,
        context_len: 2,
        history: Vec::new(),
    }));
    assert!(
        !rt.state.radio_session,
        "playing another context ends the radio session"
    );
}

/// THE BUG: sitting on the LAST track of a context, explicitly starting a NEW
/// context (clicking an album / artist / playlist) must NOT kick into radio. The
/// context swap momentarily stops the deck, and that Playing -> Stopped tick lands
/// while the stale end-of-context snapshot (at the last track, queue empty) is
/// still live, which the radio trigger would otherwise read as "the queue ended".
/// `play_context` suppresses the auto-start until the chosen track is playing.
#[test]
fn starting_a_new_context_from_the_last_track_starts_no_radio() {
    let _g = config::use_test_config_dir();
    let (mut rt, ids) = runtime_playing_a_two_track_context();
    rt.state.radio_autoplay = true;
    // Sit on the last track with the queue exhausted (the end-of-context snapshot).
    let last = *ids.last().unwrap();
    rt.state.now_playing_id = Some(last);
    rt.state.apply(&Event::Queue(soul_player_host::QueueState {
        up_next_ids: Vec::new(),
        context_ids: Vec::new(),
        context_pos: ids.len() as u32 - 1,
        context_len: ids.len() as u32,
        history: ids[..ids.len() - 1]
            .iter()
            .enumerate()
            .map(|(i, id)| (*id, i as u32))
            .collect(),
    }));
    // The user explicitly starts a DIFFERENT context (a foreign album).
    let foreign = vec![9_001u32, 9_002, 9_003];
    let before = rt.state.host.recorded_commands().len();
    rt.state.play_context(foreign.clone(), 0);
    // The swap's transient stop: a Stopped tick while the stale snapshot is live.
    let prev_playing = rt.state.playing;
    let prev_now = rt.state.now_playing_id;
    rt.state.apply(&Event::Tick(stopped_tick()));
    rt.state.maybe_start_radio(prev_playing, prev_now);
    // The only context started is the user's foreign one, no radio batch (PlayRadio) alongside.
    let started: Vec<Vec<u32>> = rt.state.host.recorded_commands()[before..]
        .iter()
        .filter_map(|c| match c {
            Command::PlayContext { ids, .. } | Command::PlayRadio { ids } => Some(ids.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        started,
        vec![foreign],
        "the only context started is the user's; no radio batch is generated"
    );
    assert!(
        !rt.state.radio_session,
        "an explicit new context starts no radio session"
    );
}

/// A headless `Tick` with a track PLAYING: the shape the backend sends once a
/// freshly-started context's first track is live. Pairs with `stopped_tick`.
fn playing_tick(id: u32) -> soul_player_host::Tick {
    soul_player_host::Tick {
        now_playing_id: Some(id),
        position_secs: 0.0,
        duration_secs: Some(180.0),
        state: PlayState::Playing,
        shuffle: false,
        repeat: RepeatMode::Off,
        volume: 1.0,
        muted: false,
        analysis_pending: 0,
    }
}

/// Fold ONE backend event exactly as the live host-event closure does: capture the
/// now-playing id + playing flag BEFORE `apply` overwrites them, apply, then run the
/// queue-end radio trigger. Replaying a whole backend sequence through this exercises
/// the real per-event decision path (not a single hand-placed trigger), so each of a
/// context swap's transient ticks is judged in turn, the way production sees them.
fn fold_event(rt: &mut Runtime<State>, ev: Event) {
    let prev_now = rt.state.now_playing_id;
    let prev_playing = rt.state.playing;
    rt.state.apply(&ev);
    rt.state.maybe_start_radio(prev_playing, prev_now);
}

/// The backend's full answer to a `play_context`: a transient headless stop while
/// the deck swaps, the Queue echo installing the new context (its `context_ids` is
/// the UPCOMING remainder, EXCLUDING the now-playing first track), then the first
/// track going live. Folded event by event, as production does.
fn replay_context_swap(rt: &mut Runtime<State>, ids: &[u32]) {
    fold_event(rt, Event::Tick(stopped_tick()));
    fold_event(
        rt,
        Event::Queue(soul_player_host::QueueState {
            up_next_ids: Vec::new(),
            context_ids: ids[1..].to_vec(),
            context_pos: 0,
            context_len: ids.len() as u32,
            history: Vec::new(),
        }),
    );
    fold_event(rt, Event::Tick(playing_tick(ids[0])));
}

/// Every `PlayContext` id-list started since `from` (the swap's own + any radio).
fn contexts_started_since(rt: &Runtime<State>, from: usize) -> Vec<Vec<u32>> {
    rt.state.host.recorded_commands()[from..]
        .iter()
        .filter_map(|c| match c {
            Command::PlayContext { ids, .. } | Command::PlayRadio { ids } => Some(ids.clone()),
            _ => None,
        })
        .collect()
}

/// THE reported bug, end to end: sitting on the LAST track of album X, the user
/// clicks Play on a DIFFERENT album Y. The real path is `play_context`, and the
/// backend answers with the full swap sequence (a transient headless stop, the
/// Queue echo installing Y, then Y's first track going live). Replaying that whole
/// sequence event by event, a radio must NEVER appear: Y is the only context ever
/// started and no radio session is live at any point. Covers the window AFTER the
/// suppression lifts, which the single-trigger swap test does not reach.
#[test]
fn playing_another_album_on_the_last_track_never_starts_a_radio() {
    let _g = config::use_test_config_dir();
    let (mut rt, x_ids) = runtime_playing_a_two_track_context();
    rt.state.radio_autoplay = true;
    // Sit on X's last track with the queue exhausted (the end-of-context snapshot).
    let last = *x_ids.last().unwrap();
    rt.state.now_playing_id = Some(last);
    rt.state.playing = true;
    rt.state.apply(&Event::Queue(soul_player_host::QueueState {
        up_next_ids: Vec::new(),
        context_ids: Vec::new(),
        context_pos: x_ids.len() as u32 - 1,
        context_len: x_ids.len() as u32,
        history: x_ids[..x_ids.len() - 1]
            .iter()
            .enumerate()
            .map(|(i, id)| (*id, i as u32))
            .collect(),
    }));

    // The user clicks Play on a foreign album Y, then the backend streams the swap.
    let y = vec![9_001u32, 9_002, 9_003];
    let before = rt.state.host.recorded_commands().len();
    rt.state.play_context(y.clone(), 0);
    replay_context_swap(&mut rt, &y);

    assert_eq!(
        contexts_started_since(&rt, before),
        vec![y],
        "only the user's album plays; no radio context is ever started"
    );
    assert!(
        !rt.state.radio_session,
        "no radio session is live after playing another album"
    );
}

/// The same bug with a radio ALREADY playing: X ended, a radio auto-started, and
/// now the user plays a different album Y. Going through `play_context` (the real
/// click path) must tear the radio down COMPLETELY (session off, generated set
/// forgotten) and play only Y, even as the backend streams the swap events.
#[test]
fn playing_another_album_tears_down_a_live_radio() {
    let _g = config::use_test_config_dir();
    let (mut rt, ids) = runtime_playing_a_two_track_context();
    rt.state.radio_autoplay = true;
    // X ends -> a radio auto-starts and is confirmed live.
    drive_to_context_end(&mut rt, &ids);
    assert!(
        rt.state.radio_session,
        "a radio is live before the user acts"
    );
    // Model the radio actually playing one of its generated tracks.
    let batch0 = rt
        .state
        .radio_context
        .as_ref()
        .and_then(|set| set.iter().copied().next())
        .expect("the live radio has a generated set");
    rt.state.now_playing_id = Some(batch0);
    rt.state.playing = true;

    // The user clicks Play on a foreign album Y, then the backend streams the swap.
    let y = vec![9_001u32, 9_002, 9_003];
    let before = rt.state.host.recorded_commands().len();
    rt.state.play_context(y.clone(), 0);
    replay_context_swap(&mut rt, &y);

    assert!(!rt.state.radio_session, "the radio session is fully ended");
    assert!(
        rt.state.radio_context.is_none(),
        "the generated radio set is forgotten"
    );
    assert_eq!(
        contexts_started_since(&rt, before),
        vec![y],
        "only the user's album is played, never a radio"
    );
}

/// A live radio never starts a SECOND radio on top of itself. If the radio's own
/// batch ran dry (the top-up fell behind) and the deck stopped at the last track,
/// the session must top up, not spawn a nested radio. The `radio_session` guard in
/// `maybe_start_radio` enforces this: the end-of-queue trigger would otherwise fire
/// (it is a genuine Playing -> Stopped on an exhausted context).
#[test]
fn a_live_radio_session_never_starts_a_second_radio() {
    let _g = config::use_test_config_dir();
    let (mut rt, _ids) = runtime_playing_a_two_track_context();
    rt.state.radio_autoplay = true;
    let radio_set = [501u32, 502, 503];
    rt.state.radio_session = true;
    rt.state.radio_context = Some(radio_set.iter().copied().collect());
    // The radio is at the end of its current batch and about to stop.
    rt.state.now_playing_id = Some(503);
    rt.state.playing = true;
    rt.state.apply(&Event::Queue(soul_player_host::QueueState {
        up_next_ids: Vec::new(),
        context_ids: Vec::new(),
        context_pos: 2,
        context_len: 3,
        history: vec![(501, 0), (502, 1)],
    }));
    let prev_playing = rt.state.playing;
    let prev_now = rt.state.now_playing_id;
    rt.state.apply(&Event::Tick(stopped_tick()));
    let before = rt.state.host.recorded_commands().len();
    rt.state.maybe_start_radio(prev_playing, prev_now);
    assert_eq!(
        contexts_started_since(&rt, before),
        Vec::<Vec<u32>>::new(),
        "a live radio session never starts a second radio batch"
    );
}

// --- Prev at the radio head: return to the parked context (backend park/restore) ---------

/// `at_radio_head` is true ONLY at the first track of a live radio that PARKED a context, with
/// nothing played behind it; it gates Prev's exit-the-radio behaviour.
#[test]
fn at_radio_head_only_at_the_first_radio_track() {
    let mut s = State::new(PlayerHandle::recording());
    s.radio_session = true;
    s.radio_parked = true;
    s.previously_played = Vec::new();
    assert!(
        s.at_radio_head(),
        "head: a live radio, a parked context, and an empty played band"
    );
    s.previously_played = vec![(1, 0)];
    assert!(
        !s.at_radio_head(),
        "a track played behind us means we walked INTO the radio, not its head"
    );
    s.previously_played = Vec::new();
    s.radio_parked = false;
    assert!(!s.at_radio_head(), "nothing parked to return to");
    s.radio_parked = true;
    s.radio_session = false;
    assert!(
        !s.at_radio_head(),
        "not while a non-radio context is playing"
    );
}

/// `return_from_radio` asks the backend to restore the parked context (`ReturnFromRadio`, which
/// brings back its position AND prev-history) and ends the radio session, KEEPING the remembered
/// batch so Next can re-enter the SAME radio.
#[test]
fn return_from_radio_restores_the_parked_context() {
    let mut s = State::new(PlayerHandle::recording());
    s.radio_session = true;
    s.radio_parked = true;
    s.radio_context = Some([77u32, 88].into_iter().collect());
    s.radio_order = vec![77, 88];
    s.return_from_radio();
    assert!(
        matches!(
            s.host.recorded_commands().last(),
            Some(Command::ReturnFromRadio)
        ),
        "the backend is asked to restore the parked context"
    );
    assert!(!s.radio_session, "the radio session ended");
    assert!(!s.radio_parked, "the parked context is consumed on return");
    assert!(s.radio_context.is_none(), "radio membership is cleared");
    assert_eq!(
        s.radio_order,
        vec![77, 88],
        "the batch is kept so Next can re-enter the SAME radio"
    );
}

/// A plain new-context start forgets the album<->radio toggle: no parked context to return to
/// and no radio to re-enter.
#[test]
fn playing_a_plain_context_forgets_the_radio_toggle() {
    let mut s = State::new(PlayerHandle::recording());
    s.radio_parked = true;
    s.radio_order = vec![4, 5, 6];
    s.play_context(vec![9, 8, 7], 0);
    assert!(!s.radio_parked, "a plain play forgets the parked context");
    assert!(
        s.radio_order.is_empty(),
        "a plain play forgets the remembered radio"
    );
}

/// End to end: a context ends, a radio auto-continues (PARKING the album in the backend), and
/// Prev at the radio head asks to restore it. The remembered batch survives for a re-enter.
#[test]
fn prev_at_the_radio_head_returns_to_the_prior_context() {
    let _g = config::use_test_config_dir();
    let (mut rt, ids) = runtime_playing_a_two_track_context();
    rt.state.radio_autoplay = true;
    drive_to_context_end(&mut rt, &ids);
    assert!(
        rt.state.radio_session,
        "a radio is live after the context ends"
    );
    assert!(
        rt.state.radio_parked,
        "the finished album is parked under the radio"
    );
    assert!(rt.state.at_radio_head(), "we sit on the first radio track");

    let before = rt.state.host.recorded_commands().len();
    rt.state.return_from_radio();
    assert!(
        matches!(
            rt.state.host.recorded_commands().get(before),
            Some(Command::ReturnFromRadio)
        ),
        "Prev at the head restores the parked album"
    );
    assert!(!rt.state.radio_session, "the radio session ended");
    assert!(
        !rt.state.radio_parked,
        "the parked context is consumed on return"
    );
    assert!(
        !rt.state.radio_order.is_empty(),
        "the left radio's batch is kept so Next can re-enter it"
    );
}

/// The album<->radio toggle's Next direction: after Prev returns to the album, Next re-enters
/// the SAME radio batch via `PlayRadio`, not a freshly generated, different one.
#[test]
fn next_after_returning_re_enters_the_same_radio() {
    let _g = config::use_test_config_dir();
    let (mut rt, ids) = runtime_playing_a_two_track_context();
    rt.state.radio_autoplay = true;
    drive_to_context_end(&mut rt, &ids);
    let batch = rt.state.radio_order.clone();
    assert!(batch.len() >= 2, "a radio batch is live");
    // Prev back to the album.
    rt.state.return_from_radio();
    assert!(
        rt.state.has_radio_to_resume(),
        "with a radio remembered, Next re-enters it"
    );
    let before = rt.state.host.recorded_commands().len();
    // Next at the album's end re-enters the remembered radio.
    rt.state.resume_radio();
    assert!(rt.state.radio_session, "the radio is live again");
    let replayed = rt.state.host.recorded_commands()[before..]
        .iter()
        .rev()
        .find_map(|c| match c {
            Command::PlayRadio { ids } => Some(ids.clone()),
            _ => None,
        })
        .expect("a radio is played");
    assert_eq!(
        replayed, batch,
        "the SAME radio batch is replayed via PlayRadio, not a different one"
    );
}

/// After returning from the radio, pressing Previous AGAIN is an ordinary previous-track: the
/// radio is cleared, so the handler sends `Command::Prev`, and the backend (which restored the
/// album WITH its real prev-history) walks the tracks actually visited. The prev-history
/// preservation itself is covered by the core/backend
/// `reinstalling_a_context_at_its_last_track_exposes_the_earlier_tracks_as_history` test.
#[test]
fn prev_after_returning_from_radio_is_an_ordinary_previous() {
    let _g = config::use_test_config_dir();
    let (mut rt, ids) = runtime_playing_a_two_track_context();
    rt.state.radio_autoplay = true;
    drive_to_context_end(&mut rt, &ids);
    assert!(rt.state.at_radio_head());
    // First Prev at the head: exit the radio (asks the backend to restore the album).
    rt.state.prev_pressed();
    // The backend restores the album at its last track and plays it.
    rt.state
        .apply(&Event::Tick(playing_tick(*ids.last().unwrap())));
    rt.state.apply(&Event::Queue(soul_player_host::QueueState {
        up_next_ids: Vec::new(),
        context_ids: Vec::new(),
        context_pos: ids.len() as u32 - 1,
        context_len: ids.len() as u32,
        history: ids[..ids.len() - 1]
            .iter()
            .enumerate()
            .map(|(i, id)| (*id, i as u32))
            .collect(),
    }));
    assert!(
        !rt.state.at_radio_head(),
        "radio is cleared, so Prev is no longer a radio exit"
    );
    // A second Prev is a plain previous-track; the backend walks the restored prev-history.
    let before = rt.state.host.recorded_commands().len();
    rt.state.prev_pressed();
    assert!(
        matches!(
            rt.state.host.recorded_commands().get(before),
            Some(Command::Prev)
        ),
        "a second Prev is an ordinary previous-track"
    );
}

/// An on-demand "Start radio" parks the current (playing) context so Prev at the head returns
/// to it, and remembers the batch for the toggle.
#[test]
fn start_radio_remembers_the_seed_as_the_return_context() {
    let _g = config::use_test_config_dir();
    let (mut rt, ids) = runtime_playing_a_two_track_context();
    // Something must be playing for there to be a context to park.
    rt.state.now_playing_id = Some(ids[0]);
    rt.state.start_radio_from(ids);
    assert!(
        rt.state.radio_session,
        "a radio starts from a two-track seed in a four-track library"
    );
    assert!(
        rt.state.radio_parked,
        "the playing context is parked under the radio"
    );
    assert!(
        !rt.state.radio_order.is_empty(),
        "the generated batch is remembered for the album<->radio toggle"
    );
}

/// A new context fully resets the queue: starting one clears the manual Up-Next
/// band (so the fresh context does not inherit leftover / radio tracks), and the
/// clear is issued before the context so it starts from an empty queue.
#[test]
fn starting_a_new_context_clears_the_manual_queue() {
    let mut s = State::new(PlayerHandle::recording());
    s.play_context(vec![1, 2, 3], 0);
    let cmds = s.host.recorded_commands();
    let clear = cmds.iter().position(|c| matches!(c, Command::ClearQueue));
    let play = cmds
        .iter()
        .position(|c| matches!(c, Command::PlayContext { .. }));
    assert!(
        clear.is_some(),
        "starting a new context clears the manual Up-Next queue"
    );
    assert!(
        play.is_some() && clear < play,
        "the queue is cleared before the new context starts"
    );
}

/// `play_context` arms the radio suppression on the track it is about to start,
/// and the suppression lifts once that track is actually the now-playing one (the
/// swap completed), so a LATER natural end of the new context can radio normally.
#[test]
fn play_context_arms_and_lifts_the_radio_suppression() {
    let mut s = State::new(PlayerHandle::recording());
    s.play_context(vec![42, 43], 0);
    assert_eq!(
        s.radio_suppress_start,
        Some(42),
        "play_context arms suppression on the chosen first track"
    );
    s.apply(&Event::Tick(soul_player_host::Tick {
        now_playing_id: Some(42),
        position_secs: 0.0,
        duration_secs: Some(100.0),
        state: PlayState::Playing,
        shuffle: false,
        repeat: RepeatMode::Off,
        volume: 1.0,
        muted: false,
        analysis_pending: 0,
    }));
    assert_eq!(
        s.radio_suppress_start, None,
        "suppression lifts once the chosen track is actually playing"
    );
}

/// A live radio keeps the manual Up-Next band topped up with its own tracks.
/// When the user then plays a DIFFERENT (non-radio) context, those leftover
/// radio tracks must be REMOVED from the queue, not merely un-badged: the user
/// asked for an album, so they should get the album plus only what THEY queued.
/// ADR 0001: only the radio's own topped-up tracks are pulled, never a track the
/// user explicitly enqueued, and never the user's context.
#[test]
fn starting_a_new_context_removes_the_radios_leftover_tracks() {
    let _g = config::use_test_config_dir();
    let mut s = State::new(PlayerHandle::recording());
    // A live radio session whose generated set is a known handful of ids.
    let radio_set = [101u32, 102, 103, 104, 105];
    s.radio_session = true;
    s.radio_context = Some(radio_set.iter().copied().collect());
    s.radio_reasons
        .insert(102, "similar to Radiohead".to_string());
    s.now_playing_id = Some(101);
    // The realistic live echo: the radio is playing (its context band is its own
    // batch) and has topped up the MANUAL band with several of its tracks. A
    // track the USER explicitly enqueued (7_777, not a radio track) sits in the
    // middle, and a radio track is duplicated (103 twice) to prove per-occurrence
    // removal.
    s.apply(&Event::Queue(soul_player_host::QueueState {
        up_next_ids: vec![102, 103, 7_777, 104, 103],
        context_ids: vec![101],
        context_pos: 0,
        context_len: 1,
        history: Vec::new(),
    }));
    assert!(
        s.radio_session,
        "the radio's own echo keeps the session live (its context is in-set)"
    );
    let before = s.host.recorded_commands().len();

    // The user plays a different album: `PlayContext` replaces only the context
    // band, so the radio's leftover tracks still sit in the manual band in the
    // echo the backend emits right after.
    s.now_playing_id = Some(9_001);
    s.apply(&Event::Queue(soul_player_host::QueueState {
        up_next_ids: vec![102, 103, 7_777, 104, 103],
        context_ids: vec![9_002, 9_003],
        context_pos: 0,
        context_len: 3,
        history: Vec::new(),
    }));

    // (a) Exactly the radio-owned rows were removed, HIGH index first so each
    // index stays valid as the band shrinks; the user's 7_777 row (index 2) is
    // never removed. RemoveFromQueue carries a manual-band INDEX, not an id.
    let removed: Vec<u32> = s
        .host
        .recorded_commands()
        .iter()
        .skip(before)
        .filter_map(|c| match c {
            Command::RemoveFromQueue(i) => Some(*i),
            _ => None,
        })
        .collect();
    assert_eq!(
        removed,
        vec![4, 3, 1, 0],
        "the radio-owned rows are removed high-index-first; the user's row (2) survives"
    );
    // (b) The session is over and no radio track is considered live anymore.
    assert!(
        !s.radio_session,
        "the session ends when a foreign context starts"
    );
    assert!(
        !s.radio_set_intersects_live(),
        "no radio track is considered live after cleanup"
    );
    assert!(
        s.radio_reasons.is_empty(),
        "the per-track reasons are cleared with the session"
    );

    // (c) No loop: the follow-up echo (as the backend re-emits the queue after
    // the removals) issues no further removals.
    let after_cleanup = s.host.recorded_commands().len();
    s.apply(&Event::Queue(soul_player_host::QueueState {
        up_next_ids: vec![7_777],
        context_ids: vec![9_002, 9_003],
        context_pos: 0,
        context_len: 3,
        history: Vec::new(),
    }));
    assert_eq!(
        s.host.recorded_commands().len(),
        after_cleanup,
        "once the session is cleared, later echoes never remove again"
    );
}

/// A `Runtime` with a LIVE radio session over a large same-artist library, so a
/// top-up has plenty of similar candidates to draw on. Returns the runtime and
/// the scanned library ids. The caller stages the live queue via an
/// `Event::Queue` and inspects the `Command::Enqueue`s the top-up issues.
/// `radio_autoplay` is irrelevant here (it gates only the queue-end START); the
/// durable session flag is what gates the refills.
fn runtime_with_live_radio_session(track_count: usize) -> (Runtime<State>, Vec<u32>) {
    let dir = e2e_lib_dir("radio_topup");
    for i in 0..track_count {
        test_fixtures::put(
            &dir,
            &format!("T{i:02}.flac"),
            &test_fixtures::flac_with_comments(&[
                "ARTIST=Radiohead",
                "ALBUM=OK Computer",
                "GENRE=Alt Rock",
                &format!("TITLE=T{i:02}"),
                &format!("TRACKNUMBER={}", i + 1),
            ]),
        );
    }
    let host = PlayerHandle::recording();
    host.set_folders(&[dir])
        .expect("scan the temp radio library");
    let mut s = State::new(host);
    let ids: Vec<u32> = s.library.iter().map(|t| t.id).collect();
    assert_eq!(ids.len(), track_count, "all fixtures scan");
    // A live session: the generated set is the whole library and a radio track
    // is playing.
    s.radio_session = true;
    s.radio_context = Some(ids.iter().copied().collect());
    s.now_playing_id = Some(ids[0]);
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let rt = Runtime::new(s, view, (1280.0, 900.0), env);
    (rt, ids)
}

/// A live radio whose upcoming buffer has run low refills itself by appending
/// more similar tracks to the MANUAL band with `Command::Enqueue` (ADR 0001:
/// the sanctioned append, never an interrupt), toward a full batch, capped per
/// event, and never re-appending a track that is already live or behind us.
#[test]
fn a_low_radio_buffer_tops_up_toward_the_target_via_enqueue() {
    let _g = config::use_test_config_dir();
    let _locale = config::use_test_locale("en");
    let (mut rt, ids) = runtime_with_live_radio_session(50);
    // A low upcoming buffer: one manual + one context track ahead (ahead = 2),
    // an earlier track in the played band as the seed. Realistic bands.
    let before = rt.state.host.recorded_commands().len();
    rt.state.apply(&Event::Queue(soul_player_host::QueueState {
        up_next_ids: vec![ids[1]],
        context_ids: vec![ids[2]],
        context_pos: 1,
        context_len: 4,
        history: vec![(ids[3], 0)],
    }));
    let enqueued: Vec<u32> = rt
        .state
        .host
        .recorded_commands()
        .iter()
        .skip(before)
        .filter_map(|c| match c {
            Command::Enqueue(id) => Some(*id),
            _ => None,
        })
        .collect();
    assert!(
        !enqueued.is_empty(),
        "a low radio buffer appends more similar tracks"
    );
    assert!(
        enqueued.len() <= RADIO_BATCH,
        "a single queue event is capped, it never enqueues thousands"
    );
    // The current track is never interrupted: no PlayContext / Play / Next.
    assert!(
        rt.state
            .host
            .recorded_commands()
            .iter()
            .skip(before)
            .all(|c| matches!(c, Command::Enqueue(_))),
        "a top-up only ever enqueues; it never interrupts the current track"
    );
    // It refills PAST the min-ahead threshold toward a full batch.
    assert!(
        2 + enqueued.len() >= RADIO_MIN_AHEAD,
        "the buffer refills toward the target"
    );
    // No duplicates: nothing already live or behind us is re-appended.
    let live: std::collections::HashSet<u32> =
        [ids[0], ids[1], ids[2], ids[3]].into_iter().collect();
    assert!(
        enqueued.iter().all(|id| !live.contains(id)),
        "a top-up never re-appends a track already in the queue/history"
    );
    assert_eq!(
        enqueued
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        enqueued.len(),
        "a top-up appends distinct tracks"
    );
}

/// A live radio whose buffer is already full tops up nothing.
#[test]
fn a_full_radio_buffer_tops_up_nothing() {
    let _g = config::use_test_config_dir();
    let (mut rt, ids) = runtime_with_live_radio_session(50);
    // At the min-ahead threshold already: RADIO_MIN_AHEAD tracks queued.
    let full: Vec<u32> = ids[1..=RADIO_MIN_AHEAD].to_vec();
    let before = rt.state.host.recorded_commands().len();
    rt.state.apply(&Event::Queue(soul_player_host::QueueState {
        up_next_ids: full,
        context_ids: Vec::new(),
        context_pos: 0,
        context_len: RADIO_MIN_AHEAD as u32 + 1,
        history: Vec::new(),
    }));
    assert_eq!(
        rt.state.host.recorded_commands().len(),
        before,
        "a full buffer issues no top-up"
    );
}

/// A NON-radio low queue is never topped up: the top-up only extends the
/// radio's own live session, never a user-curated queue (ADR 0001).
#[test]
fn a_low_non_radio_queue_tops_up_nothing() {
    let _g = config::use_test_config_dir();
    let (mut rt, ids) = runtime_with_live_radio_session(50);
    rt.state.radio_session = false;
    rt.state.radio_context = None;
    let before = rt.state.host.recorded_commands().len();
    rt.state.apply(&Event::Queue(soul_player_host::QueueState {
        up_next_ids: vec![ids[1]],
        context_ids: vec![ids[2]],
        context_pos: 1,
        context_len: 4,
        history: vec![(ids[3], 0)],
    }));
    assert_eq!(
        rt.state.host.recorded_commands().len(),
        before,
        "a non-radio low queue is never topped up"
    );
}

/// The initial batch records a short, non-empty "why" reason for its picks, and
/// a same-artist batch names that artist (so the badge tooltip can say it).
#[test]
fn a_radio_batch_records_a_why_reason_for_each_pick() {
    let _g = config::use_test_config_dir();
    let _locale = config::use_test_locale("en");
    let (mut rt, ids) = runtime_playing_a_two_track_context();
    rt.state.radio_autoplay = true;
    drive_to_context_end(&mut rt, &ids);
    assert!(
        !rt.state.radio_reasons.is_empty(),
        "the batch records why each picked track was chosen"
    );
    assert!(
        rt.state.radio_reasons.values().all(|r| !r.is_empty()),
        "every reason is a non-empty phrase"
    );
    // The seed and batch are all the same artist, so the reason names it.
    assert!(
        rt.state
            .radio_reasons
            .values()
            .any(|r| r.contains("Radiohead")),
        "a same-artist batch is explained by the artist"
    );
}

// --- Listening history: Settings UI handlers (Task 8) --------------------

/// `set_history_enabled` flips the store's live flag and persists it, in both
/// directions, and is idempotent (setting the same value twice is a no-op,
/// not an error).
#[test]
fn set_history_enabled_toggles_state_store_and_config() {
    let _g = crate::config::use_test_config_dir();
    let mut s = State::new(PlayerHandle::recording());
    assert!(!s.history.enabled(), "off by default");

    set_history_enabled(&mut s, true);
    assert!(s.history.enabled() && config::load_history_enabled());
    set_history_enabled(&mut s, true);
    assert!(
        s.history.enabled() && config::load_history_enabled(),
        "idempotent when already on"
    );

    set_history_enabled(&mut s, false);
    assert!(!s.history.enabled() && !config::load_history_enabled());
    set_history_enabled(&mut s, false);
    assert!(
        !s.history.enabled() && !config::load_history_enabled(),
        "idempotent when already off"
    );
}

/// `request_clear_history` only arms the confirm flag, it does not touch the
/// log; `confirm_clear_history` then empties the log and clears the flag.
#[test]
fn confirm_clear_history_empties_the_store() {
    let _g = crate::config::use_test_config_dir();
    let mut s = State::new(PlayerHandle::recording());
    set_history_enabled(&mut s, true);
    s.history
        .record(qualified_play(history_track_ref(1), 1_000, 200_000));
    assert_eq!(s.history.history().len(), 1);

    request_clear_history(&mut s);
    assert!(s.history_clear_confirm);
    assert_eq!(
        s.history.history().len(),
        1,
        "requesting the confirm does not clear anything yet"
    );

    confirm_clear_history(&mut s);
    assert_eq!(s.history.history().len(), 0);
    assert!(!s.history_clear_confirm);
}

/// `cancel_clear_history` only drops the confirm flag; it never touches the
/// log.
#[test]
fn cancel_clear_history_only_clears_the_flag() {
    let _g = crate::config::use_test_config_dir();
    let mut s = State::new(PlayerHandle::recording());
    set_history_enabled(&mut s, true);
    s.history
        .record(qualified_play(history_track_ref(1), 1_000, 200_000));

    request_clear_history(&mut s);
    assert!(s.history_clear_confirm);
    cancel_clear_history(&mut s);
    assert!(!s.history_clear_confirm);
    assert_eq!(
        s.history.history().len(),
        1,
        "cancelling never clears the log"
    );
}

// --- Home: re-roll seed (Task 3) -----------------------------------------

/// `refresh_home` advances the seed on every call, so the refresh control never
/// repeats the same picks twice in a row.
#[test]
fn refresh_home_advances_the_seed() {
    let _g = crate::config::use_test_config_dir();
    let mut s = State::new(PlayerHandle::recording());
    let before = s.home_seed();
    refresh_home(&mut s);
    assert_ne!(s.home_seed(), before);
    let once = s.home_seed();
    refresh_home(&mut s);
    assert_ne!(s.home_seed(), once); // advances each press
}

/// `reapply_sort` is the single choke point every library refresh (a rescan, a
/// Sources edit, a remote connect/disconnect/reconnect) funnels through before
/// returning to the view. A SETTLED change (`settled: true`, every caller except
/// `apply_partial`) must re-roll the Home seed so those changes show a fresh pick
/// instead of the same one forever.
#[test]
fn reapply_sort_rerolls_the_home_seed_on_a_settled_change() {
    let _g = crate::config::use_test_config_dir();
    let mut s = State::new(PlayerHandle::recording());
    let before = s.home_seed();
    reapply_sort(&mut s, false, true);
    assert_ne!(s.home_seed(), before);
}

/// A streaming scan partial (`apply_partial`) must NOT re-roll the Home seed:
/// the library is still growing folder-by-folder while a scan runs, re-rolling
/// on every partial would reshuffle the Home picks repeatedly mid-scan. Only the
/// terminal, SETTLED update (`apply_watch`) re-rolls, and it does so exactly once.
#[test]
fn apply_partial_does_not_reroll_the_home_seed_but_a_settled_change_does() {
    let _g = crate::config::use_test_config_dir();
    let mut s = State::new(PlayerHandle::offline());
    let before = s.home_seed();

    apply_partial(&mut s, vec![album_track(0, "A1"), album_track(1, "A2")]);
    assert_eq!(
        s.home_seed(),
        before,
        "a streaming partial must not reshuffle the Home picks mid-scan"
    );

    apply_watch(&mut s, WatchUpdate::default());
    assert_eq!(
        s.home_seed(),
        before.wrapping_add(crate::views::home::HOME_SEED_STEP),
        "the terminal, settled update re-rolls the Home picks exactly once"
    );
}

// --- Home: memoized pick layer ------------------------------------------

/// `State::home_picks` recomputes the three bento sections' album picks only on
/// a `(library_fingerprint, home_seed)` change (previously `band::featured_band`
/// and `sections::crate_digging` each resampled their own picks EVERY render, an
/// O(albums) cost per frame); a repeat read over an unchanged library/seed must
/// be a cache hit, and the three sections' picks must never overlap.
#[test]
fn home_picks_are_disjoint_and_cached() {
    let mut s = State::new(PlayerHandle::offline());
    s.library = crate::perf::generators::synth_library(2_000);
    reset_home_pick_builds();
    let a = s.home_picks();
    let b = s.home_picks(); // same (fingerprint, seed) -> cache hit, no recompute
    assert_eq!(
        home_pick_builds(),
        1,
        "home_picks must recompute only once per (fingerprint, seed)"
    );
    assert!(std::rc::Rc::ptr_eq(&a, &b));
    // Distinct: the crate-digging strip never shows the same album twice.
    let mut seen = std::collections::HashSet::new();
    for i in &a.crate_albums {
        assert!(
            seen.insert(*i),
            "album index {i} appears twice in the crate-digging strip"
        );
    }
    // a refresh re-rolls -> one more recompute
    refresh_home(&mut s);
    let _c = s.home_picks();
    assert_eq!(home_pick_builds(), 2);
}

/// `State::recently_played_albums` (the Home "Recently played" shelf) builds its O(albums)
/// album->index by-key map only on a `(library_fingerprint, history length, limit)` change;
/// a repeat read over an unchanged library/history must be a cache hit. Previously it rebuilt
/// the full map every frame Home was visible (the default landing route).
#[test]
fn recently_played_albums_memoizes_its_by_key_map() {
    let mut s = State::new(PlayerHandle::offline());
    s.library = crate::perf::generators::synth_library(2_000);
    let before = recently_played_build_count();
    let _ = s.recently_played_albums(12);
    let _ = s.recently_played_albums(12); // same library + history -> cache hit, no rebuild
    assert_eq!(
        recently_played_build_count() - before,
        1,
        "the O(albums) by-key map is built once per (library, history) change, not every call",
    );
}

// --- Home: genre-discovery pick (Task 2) --------------------------------

/// `State::home_genre_pick` recomputes only on a `(library_fingerprint,
/// home_genre_seed)` change, mirroring `home_picks`: a repeat read over an
/// unchanged library/seed must be a cache hit, and a seed change must be a miss.
#[test]
fn home_genre_pick_is_memoized_by_fingerprint_and_seed() {
    let mut s = State::new(PlayerHandle::offline());
    s.library = crate::perf::generators::synth_library(2_000);
    reset_home_genre_builds();
    let a = s.home_genre_pick();
    let b = s.home_genre_pick(); // same (fingerprint, seed) -> cache hit, no recompute
    assert_eq!(
        home_genre_builds(),
        1,
        "home_genre_pick must recompute only once per (fingerprint, seed)"
    );
    assert!(std::rc::Rc::ptr_eq(&a, &b));

    s.home_genre_seed = s
        .home_genre_seed
        .wrapping_add(crate::views::home::HOME_SEED_STEP);
    let _c = s.home_genre_pick();
    assert_eq!(
        home_genre_builds(),
        2,
        "a home_genre_seed change is a cache miss"
    );
}

/// A `home_genre_seed` bump (the auto-rotate's actual effect) reshuffles which
/// genre and/or albums the discovery pick shows.
#[test]
fn a_genre_seed_bump_changes_the_pick() {
    let mut s = State::new(PlayerHandle::offline());
    s.library = crate::perf::generators::synth_library(2_000);
    let a = s.home_genre_pick();
    s.home_genre_seed = s
        .home_genre_seed
        .wrapping_add(crate::views::home::HOME_SEED_STEP);
    let b = s.home_genre_pick();
    assert!(
        a.genre != b.genre || a.albums != b.albums,
        "a home_genre_seed bump must reshuffle the genre-discovery pick \
         (got the same genre {:?} and albums {:?} twice)",
        a.genre,
        a.albums
    );
}

/// Every album `home_genre_pick` returns actually carries the chosen genre: the
/// discovery section must never show an album that doesn't match its own
/// "More from {genre}" header.
#[test]
fn home_genre_pick_only_returns_albums_carrying_the_chosen_genre() {
    let mut s = State::new(PlayerHandle::offline());
    s.library = crate::perf::generators::synth_library(2_000);
    let disc = s.home_genre_pick();
    let albums = s.grouped_albums();
    assert!(
        !disc.albums.is_empty(),
        "a populated, genre-tagged library yields a non-empty discovery pick"
    );
    for &i in &disc.albums {
        assert!(
            albums[i].genres.iter().any(|g| g == &disc.genre),
            "album {i} ({:?}) does not carry the picked genre {:?}",
            albums[i].genres,
            disc.genre
        );
    }
}

/// An empty library (no genres at all) yields an empty discovery pick, so the
/// section hides instead of crashing or picking a nonexistent genre.
#[test]
fn home_genre_pick_is_empty_when_the_library_has_no_genres() {
    let s = State::new(PlayerHandle::offline());
    let disc = s.home_genre_pick();
    assert!(disc.albums.is_empty());
    assert!(disc.genre.is_empty());
}

/// The genre-discovery pick never surfaces the importer's "Unknown Genre"
/// sentinel bucket: a library with one real, album-bearing genre alongside an
/// Unknown-Genre album must always land on the real genre, across many seeds,
/// and every returned album must carry the chosen genre.
#[test]
fn home_genre_pick_never_picks_unknown_genre() {
    let mut s = State::new(PlayerHandle::offline());
    let track = |id: u32, genre: &str, album: &str| soul_player_host::TrackView {
        id,
        title: Some(format!("T{id}")),
        artist: Some("A".into()),
        album: Some(album.into()),
        genre: Some(genre.into()),
        duration_secs: 1.0,
        remote_source: None,
        original_date: 0,
        release_date: 0,
        loudness: None,
        format: None,
        album_key: crate::views::albums::test_album_key(Some(album)),
        ..Default::default()
    };
    s.library = vec![
        track(1, "Rock", "Rock Album"),
        track(2, "Unknown Genre", "Unknown Album"),
    ];
    for bump in 0..8u64 {
        s.home_genre_seed = crate::views::home::HOME_SEED_STEP.wrapping_mul(bump.wrapping_add(1));
        let disc = s.home_genre_pick();
        assert_ne!(
            disc.genre, "Unknown Genre",
            "home_genre_pick must never pick the Unknown Genre sentinel"
        );
        assert_eq!(disc.genre, "Rock", "the only eligible candidate is Rock");
        let albums = s.grouped_albums();
        for &i in &disc.albums {
            assert!(
                albums[i].genres.iter().any(|g| g == &disc.genre),
                "album {i} ({:?}) does not carry the picked genre {:?}",
                albums[i].genres,
                disc.genre
            );
        }
    }
}

// --- Home: genre-discovery auto-rotate timer (Task 2) --------------------

/// The genre-discovery section's ~3-minute rotation: the very FIRST tick only
/// stamps the clock, it must not rotate the seed (there is nothing to compare
/// against yet).
#[test]
fn the_first_tick_stamps_the_genre_clock_without_rotating() {
    let mut s = State::new(PlayerHandle::offline());
    assert!(s.home_genre_last_refresh.is_none());
    let before = s.home_genre_seed;
    s.apply(&Event::Tick(soul_player_host::Tick {
        now_playing_id: None,
        position_secs: 0.0,
        duration_secs: None,
        state: PlayState::Stopped,
        shuffle: false,
        repeat: RepeatMode::Off,
        volume: 1.0,
        muted: false,
        analysis_pending: 0,
    }));
    assert_eq!(
        s.home_genre_seed, before,
        "the first tick stamps the clock, it must not rotate"
    );
    assert!(s.home_genre_last_refresh.is_some());
}

/// Once the ~3-minute interval has elapsed since the last stamp, the NEXT tick
/// rotates the genre-discovery seed exactly once (the auto-rotate this task adds).
#[test]
fn a_tick_past_the_interval_rotates_the_genre_seed() {
    let mut s = State::new(PlayerHandle::offline());
    s.home_genre_last_refresh =
        Some(std::time::Instant::now() - std::time::Duration::from_secs(181));
    let before = s.home_genre_seed;
    s.apply(&Event::Tick(soul_player_host::Tick {
        now_playing_id: None,
        position_secs: 0.0,
        duration_secs: None,
        state: PlayState::Stopped,
        shuffle: false,
        repeat: RepeatMode::Off,
        volume: 1.0,
        muted: false,
        analysis_pending: 0,
    }));
    assert_eq!(
        s.home_genre_seed,
        before.wrapping_add(crate::views::home::HOME_SEED_STEP),
        "a tick past the 3-minute interval rotates the genre-discovery seed exactly once"
    );
}

/// A tick BEFORE the interval elapses must not rotate (no premature reshuffle).
#[test]
fn a_tick_before_the_interval_does_not_rotate_the_genre_seed() {
    let mut s = State::new(PlayerHandle::offline());
    s.home_genre_last_refresh = Some(std::time::Instant::now());
    let before = s.home_genre_seed;
    s.apply(&Event::Tick(soul_player_host::Tick {
        now_playing_id: None,
        position_secs: 0.0,
        duration_secs: None,
        state: PlayState::Stopped,
        shuffle: false,
        repeat: RepeatMode::Off,
        volume: 1.0,
        muted: false,
        analysis_pending: 0,
    }));
    assert_eq!(
        s.home_genre_seed, before,
        "not due yet, the tick must not rotate"
    );
}

/// The Home page's single global refresh control advances BOTH `home_seed`
/// and `home_genre_seed` (a fresh pick for every rotating section at once)
/// and re-stamps `home_genre_last_refresh`, restarting the genre-discovery
/// auto-rotate clock from the moment of this manual refresh.
#[test]
fn refresh_home_all_advances_both_seeds_and_stamps_the_clock() {
    let mut s = State::new(PlayerHandle::offline());
    let before_home_seed = s.home_seed;
    let before_genre_seed = s.home_genre_seed;
    assert!(s.home_genre_last_refresh.is_none());
    refresh_home_all(&mut s);
    assert_eq!(
        s.home_seed,
        before_home_seed.wrapping_add(crate::views::home::HOME_SEED_STEP),
        "a global refresh must advance the random/crate-digging seed"
    );
    assert_eq!(
        s.home_genre_seed,
        before_genre_seed.wrapping_add(crate::views::home::HOME_SEED_STEP),
        "a global refresh must advance the genre-discovery seed"
    );
    assert!(
        s.home_genre_last_refresh.is_some(),
        "a global refresh must stamp the genre auto-rotate clock"
    );
}

#[test]
fn scrolling_the_albums_grid_records_its_offset() {
    use rune::{Env, Runtime};
    let mut s = State::new(PlayerHandle::offline());
    s.library = (0..400u32)
        .map(|i| {
            artist_album_track(
                i,
                &format!("Artist {}", i % 40),
                &format!("Album {}", i % 80),
            )
        })
        .collect();
    s.warmer.wire();
    s.route = Route::Albums;
    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 900.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.update(|s: &mut State, _tx: &mut Tx| s.settle_warm());
    rt.frame(0.0);
    rt.update(|_s, tx: &mut Tx| tx.scroll_to_instant("albums-scroll", 0.0, 600.0));
    rt.frame(0.016);
    let recorded = crate::scroll::offset("albums-scroll").unwrap_or(0.0);
    assert!(
        (recorded - 600.0).abs() < 2.0,
        "the grid's offset was recorded, got {recorded}"
    );
}

/// Ctrl+End and Ctrl+Home, the rebindable `ScrollTop`/`ScrollBottom` shortcuts, drive the
/// route's active list through `dispatch_shortcut` -> `scroll::scroll_key_for` ->
/// `Tx::scroll_to_bottom`/`scroll_to_y`, and the recorded offset (wired by
/// `on_scroll_offset` -> `scroll::record` on the albums grid) reflects it.
#[test]
fn ctrl_end_then_ctrl_home_scroll_the_active_list() {
    use rune::{Env, Runtime};
    // A library big enough to be scrollable.
    let mut s = State::new(PlayerHandle::offline());
    s.library = (0..400u32)
        .map(|i| {
            artist_album_track(
                i,
                &format!("Artist {}", i % 40),
                &format!("Album {}", i % 80),
            )
        })
        .collect();
    s.warmer.wire();
    s.route = Route::Albums;
    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 900.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    rt.update(|s: &mut State, _tx: &mut Tx| s.settle_warm());
    rt.frame(0.0);
    // Ctrl+End scrolls to the bottom.
    rt.update(|s: &mut State, tx: &mut Tx| {
        handle_key(
            s,
            &KeyEvent {
                key: Key::End,
                mods: Mods {
                    ctrl: true,
                    ..Default::default()
                },
            },
            tx,
        );
    });
    rt.frame(0.016);
    let bottom = crate::scroll::offset("albums-scroll").unwrap_or(0.0);
    assert!(
        bottom > 0.0,
        "ctrl+end moved the albums grid off the top, got {bottom}"
    );
    // Ctrl+Home returns to the top.
    rt.update(|s: &mut State, tx: &mut Tx| {
        handle_key(
            s,
            &KeyEvent {
                key: Key::Home,
                mods: Mods {
                    ctrl: true,
                    ..Default::default()
                },
            },
            tx,
        );
    });
    rt.frame(0.032);
    let top = crate::scroll::offset("albums-scroll").unwrap_or(-1.0);
    assert!(
        top <= 1.0,
        "ctrl+home returned the albums grid to the top, got {top}"
    );
}

fn scrollable_albums_runtime() -> (rune::Runtime<State>,) {
    use rune::{Env, Runtime};
    let mut s = State::new(PlayerHandle::offline());
    s.library = (0..400u32)
        .map(|i| {
            artist_album_track(
                i,
                &format!("Artist {}", i % 40),
                &format!("Album {}", i % 80),
            )
        })
        .collect();
    s.warmer.wire();
    s.media.wire(std::sync::Arc::new(|| {}));
    s.route = Route::Albums;
    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 900.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    // Without this, `rt.frame()` never drives `spectrum_poll`, so `scroll_restore_poll`
    // (called from inside it) never runs and the restore/clamp machinery under test is
    // never exercised (see the other `rt.poll = Some(spectrum_poll);` call sites).
    rt.poll = Some(spectrum_poll);
    rt.update(|s: &mut State, _tx: &mut Tx| s.settle_warm());
    rt.frame(0.0);
    (rt,)
}

#[test]
fn back_out_of_an_album_restores_the_grid_offset() {
    let (mut rt,) = scrollable_albums_runtime();
    // Scroll the grid, then open an album (via navigate_to), then go back.
    rt.update(|_s, tx: &mut Tx| tx.scroll_to_instant("albums-scroll", 0.0, 600.0));
    rt.frame(0.016);
    rt.update(|s: &mut State, _tx| {
        let r = s
            .grouped_albums_ready()
            .and_then(|a| a.first().map(|a| a.open_ref()));
        navigate_to(s, Route::Album, r, None, None, None);
    });
    // Dwell on the album detail page a realistic several frames (not just one): rune
    // keeps an exited viewport's OWN scroll state alive for a few frames past its
    // unmount (same grace period any exited viewport gets), so a too-short dwell would
    // let this test pass by riding THAT instead of proving our restore path works.
    for i in 0..10 {
        rt.frame(0.032 + i as f64 * 0.016);
    }
    rt.update(|s: &mut State, _tx| go_back(s));
    // Pump a few frames so the restore poll re-applies after the grid remounts.
    for i in 0..6 {
        rt.frame(0.2 + i as f64 * 0.016);
    }
    let restored = crate::scroll::offset("albums-scroll").unwrap_or(0.0);
    assert!(
        (restored - 600.0).abs() < 2.0,
        "back restored the grid to ~600, got {restored}"
    );
    assert!(rt.state.route == Route::Albums);
}

#[test]
fn a_sidebar_switch_does_not_restore_scroll() {
    let (mut rt,) = scrollable_albums_runtime();
    rt.update(|_s, tx: &mut Tx| tx.scroll_to_instant("albums-scroll", 0.0, 600.0));
    rt.frame(0.016);
    // Sidebar nav sets route directly and clears history (no NavEntry, no saved offset).
    rt.update(|s: &mut State, _tx| {
        s.route = Route::Artists;
        s.nav_history.clear();
    });
    // Dwell on Artists long enough for rune to actually drop the departed
    // "albums-scroll" viewport's scroll state (it lingers a few frames after
    // unmount, mid its own exit teardown, same as any exited viewport); a single
    // away-frame would still see the OLD offset on the very next remount, which
    // would conflate rune's own exit lag with our restore mechanism actually
    // firing. Neither `pending_scroll_restore` nor `scroll::offset` is touched by
    // this path (no `navigate_to`/`go_back`), so this is purely rune settling.
    for i in 0..10 {
        rt.frame(0.032 + i as f64 * 0.016);
    }
    rt.update(|s: &mut State, _tx| {
        s.route = Route::Albums;
    });
    for i in 0..6 {
        rt.frame(0.2 + i as f64 * 0.016);
    }
    let after = crate::scroll::offset("albums-scroll").unwrap_or(0.0);
    assert!(
        after <= 1.0,
        "a sidebar re-entry starts at the top, got {after}"
    );
}

#[test]
fn restore_clamps_and_releases_when_the_list_shrank() {
    let (mut rt,) = scrollable_albums_runtime();
    rt.update(|_s, tx: &mut Tx| tx.scroll_to_instant("albums-scroll", 0.0, 600.0));
    rt.frame(0.016);
    rt.update(|s: &mut State, _tx| {
        let r = s
            .grouped_albums_ready()
            .and_then(|a| a.first().map(|a| a.open_ref()));
        navigate_to(s, Route::Album, r, None, None, None);
    });
    rt.frame(0.032);
    // Shrink the library so the grid is now short (max offset << 600).
    rt.update(|s: &mut State, _tx| {
        s.library.truncate(8);
        *s.albums_cache.borrow_mut() = None;
    });
    rt.update(|s: &mut State, _tx| go_back(s));
    for i in 0..8 {
        rt.frame(0.06 + i as f64 * 0.016);
    }
    assert!(
        rt.state.pending_scroll_restore.is_none(),
        "the restore released within its frame budget"
    );
}

fn scrollable_genre_runtime() -> (rune::Runtime<State>,) {
    use rune::{Env, Runtime};
    let mut s = State::new(PlayerHandle::offline());
    s.library = (0..400u32).map(|i| genre_track(i, "Rock")).collect();
    s.warmer.wire();
    s.media.wire(std::sync::Arc::new(|| {}));
    s.route = Route::Genre;
    s.open_genre = Some("Rock".into());
    let mut rt = Runtime::new(
        s,
        view,
        (1100.0, 900.0),
        Env {
            system_dark: true,
            scale: 2.0,
        },
    );
    // Without this, `rt.frame()` never drives `spectrum_poll`, so `scroll_restore_poll`
    // (called from inside it) never runs and the restore/clamp machinery under test is
    // never exercised (see the other `rt.poll = Some(spectrum_poll);` call sites).
    rt.poll = Some(spectrum_poll);
    rt.update(|s: &mut State, _tx: &mut Tx| s.settle_warm());
    rt.frame(0.0);
    (rt,)
}

#[test]
fn back_out_of_a_genre_destination_restores_the_tracks_offset() {
    let (mut rt,) = scrollable_genre_runtime();
    // Scroll the genre detail's own track list, then navigate away (as if following a
    // track link to Now Playing, or hopping to the Genres list) and come back.
    rt.update(|_s, tx: &mut Tx| tx.scroll_to_instant("genre-tracks-scroll", 0.0, 600.0));
    rt.frame(0.016);
    rt.update(|s: &mut State, _tx| {
        navigate_to(s, Route::Genres, None, None, None, None);
    });
    // Dwell on the Genres list a realistic several frames (not just one): rune keeps an
    // exited viewport's OWN scroll state alive for a few frames past its unmount (same
    // grace period any exited viewport gets), so a too-short dwell would let this test
    // pass by riding THAT instead of proving our restore path works.
    for i in 0..10 {
        rt.frame(0.032 + i as f64 * 0.016);
    }
    rt.update(|s: &mut State, _tx| go_back(s));
    // Pump a few frames so the restore poll re-applies after the genre detail remounts.
    for i in 0..6 {
        rt.frame(0.2 + i as f64 * 0.016);
    }
    let restored = crate::scroll::offset("genre-tracks-scroll").unwrap_or(0.0);
    assert!(
        (restored - 600.0).abs() < 2.0,
        "back restored the genre tracks list to ~600, got {restored}"
    );
    assert!(rt.state.route == Route::Genre);
    assert_eq!(rt.state.open_genre.as_deref(), Some("Rock"));
}

// ---- macOS traffic lights vs the title-bar back arrow -------------------------
//
// On macOS Rune keeps the native traffic lights over the app's titlebar band at
// its leading edge and reports how far they reach as `ChromeInsets::leading`
// (0 in full screen, where they hide, and on every other platform). The back
// arrow lives at the band's leading edge too, so whenever the band itself starts
// near the window's left edge (sidebar collapsed, or the mobile single-pane
// layout) the arrow must start past the lights or it is drawn, and clicked,
// underneath them.

/// The leading inset a real macOS window reports for our titlebar: derived from
/// Rune's own traffic-light metrics at `TRAFFIC_LIGHTS`, so it tracks Rune rather
/// than a magic number.
fn mac_traffic_light_insets() -> rune::ChromeInsets {
    let chrome = rune::Chrome {
        full_size_content: true,
        traffic_lights: Some(views::titlebar::TRAFFIC_LIGHTS),
        drag_regions: true,
    };
    let mut insets = rune::ChromeInsets::default();
    insets.leading = chrome.titlebar_inset();
    insets.height = views::titlebar::HEIGHT;
    insets
}

/// Boot at `w` wide with the macOS traffic lights reported (or, with
/// `full_screen`, the zero inset macOS reports once they hide).
fn booted_mac(w: f32, full_screen: bool, mutate: impl FnOnce(&mut State)) -> Runtime<State> {
    let mut rt = booted(w, 720.0, mutate);
    let insets = if full_screen {
        let mut i = rune::ChromeInsets::default();
        i.height = views::titlebar::HEIGHT;
        i
    } else {
        mac_traffic_light_insets()
    };
    rt.set_chrome_insets(insets);
    rt.settle_all();
    rt.frame(0.0);
    rt.frame(0.0);
    rt
}

fn left_of(rt: &Runtime<State>, key: &str) -> f32 {
    rt.presented(key)
        .unwrap_or_else(|| panic!("{key} renders"))
        .0[0]
}

#[test]
fn collapsed_sidebar_back_arrow_clears_the_macos_traffic_lights() {
    let lights = mac_traffic_light_insets().leading;
    assert!(lights > 60.0, "sanity: the lights reach {lights}pt in");
    let rt = booted_mac(1100.0, false, |s| {
        s.sidebar_collapsed = true;
        s.route = Route::Settings;
    });
    let x = left_of(&rt, "detail-back");
    assert!(
        x >= lights,
        "back arrow starts at x={x}, under the traffic lights (they end at {lights})"
    );
}

#[test]
fn mobile_back_arrow_clears_the_macos_traffic_lights() {
    let lights = mac_traffic_light_insets().leading;
    let rt = booted_mac(500.0, false, |s| {
        s.route = Route::Albums;
        s.mobile_show_content = true;
    });
    let x = left_of(&rt, "mobile-back");
    assert!(
        x >= lights,
        "mobile back starts at x={x}, under the traffic lights (they end at {lights})"
    );
}

/// In full screen macOS hides the lights and reports a zero inset: the arrow
/// reclaims the corner instead of leaving a dead gap.
#[test]
fn full_screen_back_arrow_returns_flush_to_the_leading_edge() {
    let rt = booted_mac(1100.0, true, |s| {
        s.sidebar_collapsed = true;
        s.route = Route::Settings;
    });
    let x = left_of(&rt, "detail-back");
    assert!(
        x <= STRIP_WIDTH + 0.5,
        "full screen: back sits flush right of the collapsed rail, got x={x}"
    );
    let rt = booted_mac(500.0, true, |s| {
        s.route = Route::Albums;
        s.mobile_show_content = true;
    });
    let x = left_of(&rt, "mobile-back");
    assert!(
        x.abs() < 0.5,
        "full screen: mobile back is flush at x=0, got {x}"
    );
}

/// An open sidebar already sits under the lights, so the arrow keeps hugging it,
/// exactly where it is with no lights at all.
#[test]
fn open_sidebar_back_arrow_is_unmoved_by_the_traffic_lights() {
    let setup = |s: &mut State| {
        s.sidebar_collapsed = false;
        s.route = Route::Settings;
    };
    let rt = booted_mac(1100.0, false, setup);
    let sidebar_w = rt.state.sidebar_width;
    let with_lights = left_of(&rt, "detail-back");
    let without = left_of(&booted_mac(1100.0, true, setup), "detail-back");
    assert!(
        (with_lights - without).abs() < 0.5,
        "open sidebar: back moved from {without} to {with_lights}"
    );
    assert!(
        (with_lights - sidebar_w).abs() < 1.0,
        "and hugs the sidebar's edge, got x={with_lights}"
    );
}

/// Switching INTO full screen (or out) moves the arrow on the very next frame:
/// Rune re-runs the view when the insets change, and nothing caches the offset.
#[test]
fn back_arrow_tracks_traffic_light_changes_live() {
    let lights = mac_traffic_light_insets().leading;
    let mut rt = booted_mac(1100.0, false, |s| {
        s.sidebar_collapsed = true;
        s.route = Route::Settings;
    });
    assert!(left_of(&rt, "detail-back") >= lights);
    let mut fs = rune::ChromeInsets::default();
    fs.height = views::titlebar::HEIGHT;
    rt.set_chrome_insets(fs);
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        left_of(&rt, "detail-back") < lights,
        "entering full screen reclaims the corner"
    );
    rt.set_chrome_insets(mac_traffic_light_insets());
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        left_of(&rt, "detail-back") >= lights,
        "leaving full screen clears the lights again"
    );
}

/// Rune's own `--chrome` rule, applied to every OS in CI: with the macOS traffic
/// lights reported, no visible text, icon or control may come within 4 pt of a
/// light, on any route, in either layout where the band reaches the window's
/// leading edge (collapsed sidebar, mobile content screen). Rune's `--chrome`
/// snapshot check only sees real macOS insets on a Mac host, so this keeps the
/// guarantee for every future leading control, not just the back arrow.
#[test]
fn nothing_drawn_under_the_macos_traffic_lights() {
    let lights = rune::Chrome {
        full_size_content: true,
        traffic_lights: Some(views::titlebar::TRAFFIC_LIGHTS),
        drag_regions: true,
    }
    .traffic_light_rects()
    .expect("a full-size-content titlebar has traffic lights");
    // Rune's zone: the three lights' bounds, grown by 4 pt.
    let zone = [
        lights[0][0] - 4.0,
        lights[0][1] - 4.0,
        lights[2][0] + lights[2][2] + 4.0,
        lights[0][1] + lights[0][3] + 4.0,
    ];
    let routes = [
        ("Home", Route::Home),
        ("Library", Route::Library),
        ("Albums", Route::Albums),
        ("Settings", Route::Settings),
        ("NowPlaying", Route::NowPlaying),
        ("Lyrics", Route::Lyrics),
    ];
    for (w, collapsed, mobile_content) in [(1100.0, true, false), (500.0, false, true)] {
        for (name, route) in routes {
            let rt = booted_mac(w, false, |s| {
                s.sidebar_collapsed = collapsed;
                s.mobile_show_content = mobile_content;
                s.route = route;
            });
            for e in rt.elements() {
                let drawn = e.text.is_some() || matches!(e.role, "icon" | "button" | "textbox");
                let r = e.rect;
                let hits = drawn
                    && e.opacity > 0.01
                    && r[2] > 0.0
                    && r[3] > 0.0
                    && r[0] < zone[2]
                    && r[0] + r[2] > zone[0]
                    && r[1] < zone[3]
                    && r[1] + r[3] > zone[1];
                assert!(
                    !hits,
                    "{name} at {w}pt wide: {} {:?} sits under the traffic lights",
                    e.path, r
                );
            }
        }
    }
}

/// Regression for the Manage tab: an available firmware release surfaces the Update
/// button, and a non-empty library surfaces the album checklist (Select-all, the
/// Import button, and a row per album). We assert these controls RENDER; actually
/// flashing (GitHub download + DFU) and importing (copy to the device) have real side
/// effects and are covered by the host + hardware tests, not this render test.
#[test]
fn device_manage_tab_shows_firmware_and_import_controls() {
    let mut s = State::new(PlayerHandle::offline());
    s.devices = crate::devices::test_connected_device();
    s.devices_open = true;
    s.devices_tab = crate::devices::DeviceTab::Manage;
    // Two tracks in one album (synth `album_key` 0), and an available release.
    s.library = synth_tracks(2);
    s.import_selection = std::iter::once(0u32).collect();
    s.firmware_update =
        crate::devices::FirmwareCheck::Done(crate::devices::FirmwareUpdate::Available {
            version: "v0.3.1".to_string(),
            notes: None,
            asset_url: Some(
                "https://example.invalid/soul-audio-listener-fw-v0.3.1.bin".to_string(),
            ),
        });
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1280.0, 900.0), env);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);

    assert!(
        rt.find("device-flash").is_some(),
        "an available release surfaces the Update button"
    );
    assert!(
        rt.find("device-import-all").is_some(),
        "the Select-all toggle is shown"
    );
    assert!(
        rt.find("device-import-lib").is_some(),
        "the Import button is shown"
    );
    assert!(
        rt.find("device-album-0").is_some(),
        "the library's album appears as a checklist row"
    );
}

/// The device-import checklist's search box filters the album list live: a matching
/// query keeps the album row, a non-matching one hides it.
#[test]
fn device_import_search_filters_the_album_checklist() {
    let mut s = State::new(PlayerHandle::offline());
    s.devices = crate::devices::test_connected_device();
    s.devices_open = true;
    s.devices_tab = crate::devices::DeviceTab::Manage;
    s.library = synth_tracks(2); // one album: "Album 0" by "Artist 0" (album_key 0)
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1280.0, 900.0), env);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        rt.find("device-import-search").is_some(),
        "the import search box renders"
    );
    assert!(
        rt.find("device-album-0").is_some(),
        "the album shows with no query"
    );

    rt.update(|st: &mut State, _tx: &mut Tx| st.import_search = rune::TextEdit::new("album 0"));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        rt.find("device-album-0").is_some(),
        "a matching query keeps the album"
    );

    rt.update(|st: &mut State, _tx: &mut Tx| st.import_search = rune::TextEdit::new("zzzznope"));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        rt.find("device-album-0").is_none(),
        "a non-matching query hides the album"
    );
}

/// A running import renders a determinate progress bar (keyed) in place of the
/// checklist, and once done shows the summary line (no bar).
#[test]
fn device_import_shows_a_progress_bar_while_copying() {
    use crate::devices::{ImportProgress, ImportState, ImportSummary};
    let mut s = State::new(PlayerHandle::offline());
    s.devices = crate::devices::test_connected_device();
    s.devices_open = true;
    s.devices_tab = crate::devices::DeviceTab::Manage;
    s.library = synth_tracks(2);
    s.import = ImportState::Running(ImportProgress::Copying {
        done_files: 1,
        total_files: 2,
        done_bytes: 500_000,
        total_bytes: 1_000_000,
    });
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1280.0, 900.0), env);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        rt.find("device-import-progress").is_some(),
        "a copying import shows the determinate progress bar"
    );
    // While copying, the checklist is replaced by the live status.
    assert!(
        rt.find("device-album-0").is_none(),
        "the checklist is hidden during the copy"
    );

    // When it finishes, the bar gives way to the summary line (no progress bar).
    rt.update(|st: &mut State, _tx: &mut Tx| {
        st.import = ImportState::Succeeded(ImportSummary {
            files: 2,
            skipped: 0,
            covers: 1,
            playlists: 0,
            removed: 0,
            indexed: true,
            dsp: false,
            bytes: 1_000_000,
        });
    });
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        rt.find("device-import-progress").is_none(),
        "the progress bar is gone once the import succeeds"
    );
}

/// The import checklist's Albums / Artists axis switch: selecting Artists lists artist
/// rows instead of album rows, and pressing an artist row selects that artist's albums.
#[test]
fn device_import_artist_axis_lists_and_selects_by_artist() {
    let mut s = State::new(PlayerHandle::offline());
    s.devices = crate::devices::test_connected_device();
    s.devices_open = true;
    s.devices_tab = crate::devices::DeviceTab::Manage;
    s.library = synth_tracks(2); // one artist ("Artist 0"), one album (album_key 0)
    s.import_axis = crate::devices::ImportAxis::Artists;
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1280.0, 900.0), env);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        rt.find("device-import-axis-artists").is_some(),
        "the Artists axis pill renders"
    );
    assert!(
        rt.find("device-artist-0").is_some(),
        "an artist row shows on the Artists axis"
    );
    assert!(
        rt.find("device-album-0").is_none(),
        "album rows are hidden on the Artists axis"
    );

    // Pressing the artist row selects all of that artist's albums.
    click_key(&mut rt, "device-artist-0");
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        rt.state.import_selection.contains(&0),
        "toggling the artist selects its album (album_key 0)"
    );
}

/// The device sync preview renders a "Check device" button and, once a diff is ready,
/// a result line summarising new vs already-present files.
#[test]
fn device_import_sync_preview_shows_new_vs_present() {
    use crate::devices::{DiffState, ImportDiff};
    let mut s = State::new(PlayerHandle::offline());
    s.devices = crate::devices::test_connected_device();
    s.devices_open = true;
    s.devices_tab = crate::devices::DeviceTab::Manage;
    s.library = synth_tracks(2);
    s.import_selection = std::iter::once(0u32).collect();
    s.import_diff = DiffState::Ready(ImportDiff {
        new_files: 3,
        new_bytes: 1_200_000,
        present_files: 2,
        present_bytes: 500_000,
        extra_files: 0,
        extra_bytes: 0,
    });
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1280.0, 900.0), env);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        rt.find("device-import-diff").is_some(),
        "the Check device button renders"
    );
    assert!(
        rt.find("device-import-diff-result").is_some(),
        "the computed sync preview line renders when a diff is ready"
    );
}

/// The "also copy playlists" toggle renders and flips `import_playlists` when pressed.
#[test]
fn device_import_copy_playlists_toggle_flips_the_flag() {
    let mut s = State::new(PlayerHandle::offline());
    s.devices = crate::devices::test_connected_device();
    s.devices_open = true;
    s.devices_tab = crate::devices::DeviceTab::Manage;
    s.library = synth_tracks(2);
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1280.0, 900.0), env);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        rt.find("device-import-playlists").is_some(),
        "the copy-playlists toggle renders"
    );
    assert!(!rt.state.import_playlists, "off by default");
    click_key(&mut rt, "device-import-playlists");
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        rt.state.import_playlists,
        "pressing the toggle enables playlist copy"
    );
}

/// The mirror toggle renders and flips `import_mirror` (the destructive, manifest-scoped
/// "remove deselected" sync mode) when pressed.
#[test]
fn device_import_mirror_toggle_flips_the_flag() {
    let mut s = State::new(PlayerHandle::offline());
    s.devices = crate::devices::test_connected_device();
    s.devices_open = true;
    s.devices_tab = crate::devices::DeviceTab::Manage;
    s.library = synth_tracks(2);
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1280.0, 900.0), env);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        rt.find("device-import-mirror").is_some(),
        "the mirror toggle renders"
    );
    assert!(!rt.state.import_mirror, "off by default");
    click_key(&mut rt, "device-import-mirror");
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        rt.state.import_mirror,
        "pressing the toggle enables mirror mode"
    );
}

/// The "copy EQ/DSP profiles" toggle renders and flips `import_dsp` when pressed.
#[test]
fn device_import_dsp_toggle_flips_the_flag() {
    let mut s = State::new(PlayerHandle::offline());
    s.devices = crate::devices::test_connected_device();
    s.devices_open = true;
    s.devices_tab = crate::devices::DeviceTab::Manage;
    s.library = synth_tracks(2);
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1280.0, 900.0), env);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        rt.find("device-import-dsp").is_some(),
        "the EQ/DSP profiles toggle renders"
    );
    assert!(!rt.state.import_dsp, "off by default");
    click_key(&mut rt, "device-import-dsp");
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        rt.state.import_dsp,
        "pressing the toggle enables EQ/DSP profile copy"
    );
}

/// The "Format SD card" button arms a typed confirmation (it does not format on a single
/// click); the destructive erase+format button only appears once armed.
#[test]
fn device_format_button_arms_a_typed_confirmation() {
    let mut s = State::new(PlayerHandle::offline());
    s.devices = crate::devices::test_connected_device();
    s.devices_open = true;
    s.devices_tab = crate::devices::DeviceTab::Manage;
    s.library = synth_tracks(2);
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1280.0, 900.0), env);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        rt.find("device-format").is_some(),
        "the Format SD card button renders"
    );
    assert!(
        rt.find("device-format-confirm").is_none(),
        "no confirmation field until armed"
    );

    click_key(&mut rt, "device-format");
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        matches!(rt.state.format, crate::devices::FormatState::Arming),
        "clicking Format arms the confirmation rather than formatting"
    );
    assert!(
        rt.find("device-format-confirm").is_some(),
        "the typed confirmation field shows once armed"
    );
    assert!(
        rt.find("device-format-go").is_some(),
        "the erase + format button shows once armed"
    );
}

/// A running firmware flash renders the phased flash progress UI (keyed), while it is
/// downloading the image, in place of the Update button.
#[test]
fn device_flash_shows_the_phased_progress_ui() {
    use crate::devices::{FlashProgress, FlashState};
    let mut s = State::new(PlayerHandle::offline());
    s.devices = crate::devices::test_connected_device();
    s.devices_open = true;
    s.devices_tab = crate::devices::DeviceTab::Manage;
    s.flash = FlashState::Flashing(FlashProgress::Downloading {
        done: 200_000,
        total: 440_000,
    });
    let env = Env {
        system_dark: true,
        scale: 2.0,
    };
    let mut rt = Runtime::new(s, view, (1280.0, 900.0), env);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        rt.find("device-flash-progress").is_some(),
        "an in-flight flash shows the phased progress UI"
    );
    assert!(
        rt.find("device-flash").is_none(),
        "the Update button is replaced by the progress UI while flashing"
    );
}
