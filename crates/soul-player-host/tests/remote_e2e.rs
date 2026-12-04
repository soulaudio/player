//! Acceptance E2E: add a remote source, sync its `.soulidx`, browse the
//! aggregated library, and play a real remote track end to end, against a
//! REAL in-process `soul-server`, not a faked HTTP boundary.
//!
//! This is the "add source and syncing .soulidx working, showing the albums
//! etc and being able to play tracks" deliverable, proven as one flow:
//! 1. stand up a real server over a small library of tagged fixtures,
//! 2. log in through the REAL standards-based OAuth 2.1 Authorization-Code
//!    +PKCE flow (simulating the system browser with a non-redirecting
//!    `reqwest` client, the same way `soul_player_host::remote`'s own
//!    `oauth_code_exchange_and_refresh` test does) and
//!    `PlayerHandle::add_remote_source_with_tokens` (the public API a head
//!    calls once it holds a `Tokens` pair),
//! 3. assert the aggregate `views()` reflects the synced catalog,
//! 4. resolve a remote track id through the same client-side resolution
//!    (`soul_player_host::remote`) and decode real audio from the
//!    downloaded bytes.

use std::fs;
use std::sync::Arc;

use soul_audio_core::Decoder;
use soul_player_backend::library::TrackSource;
use soul_player_host::PlayerHandle;
use soul_player_host::remote::{DownloadCache, MediaFetch, RemoteLibrary, RemoteServer};

mod support;
use support::{oauth_login, start_server};

#[test]
fn remote_add_sync_browse_play() {
    // Three real, differently-containered fixtures with readable tags, the
    // server's whole "library".
    const FIXTURES: &[&str] = &["meta.aiff", "meta.caf", "meta.flac"];
    let server = start_server(FIXTURES);

    // --- 1/2. Log in via the REAL browser-facing OAuth 2.1 flow, then add +
    //        sync through the public API a head actually calls once it
    //        holds a `Tokens` pair. (The interactive `add_remote_source`
    //        itself, opening the system browser + the loopback catcher,
    //        is E4's job to wire into a head and exercise interactively;
    //        this E2E test drives the standards login headlessly the same
    //        way `soul_player_host::remote`'s own
    //        `oauth_code_exchange_and_refresh` test does, then hands the
    //        resulting tokens straight to `add_remote_source_with_tokens`.)
    let handle = PlayerHandle::offline();
    let tokens = oauth_login(&server.url, "e2e", "pw");
    let access_token = tokens.access.clone();
    handle
        .add_remote_source_with_tokens(&server.url, tokens)
        .expect("add remote source: fetch the index, fold it into the library");

    // --- 3. Browse: the synced `.soulidx` populated the aggregate library. ---
    let views = handle.views();
    assert_eq!(
        views.len(),
        FIXTURES.len(),
        "expected one browsable view per fixture synced from the server, got {views:?}"
    );
    // Every fixture here is the same reference piece (Kimiko Ishizaka's "Aria"
    // from the Open Goldberg Variations, muxed into several containers), a
    // known, stable title every synced view should carry, proving the real
    // `.soulidx` tags round-tripped through the wire protocol, not just a
    // track count.
    assert!(
        views.iter().all(|v| v.title.as_deref() == Some("Aria")),
        "expected every synced view titled \"Aria\", got {views:?}"
    );
    assert!(
        views
            .iter()
            .any(|v| v.album.as_deref() == Some("Open Goldberg Variations")),
        "expected at least one synced view to carry its album tag, got {views:?}"
    );

    // --- 4. Play: resolve a remote track id through the SAME client-side
    //        resolution `add_remote_source_with_tokens` uses (fetch_index ->
    //        RemoteLibrary), then decode real audio via `open_decoder`, the
    //        STREAMING path (HTTP Range + `open_seekable_src`), not a
    //        download-then-play. A separate `DownloadCache` (own temp dir) so
    //        this doesn't share the host's real on-disk cache; it's only
    //        there as `open_decoder`'s fallback, and the assertion below
    //        proves the happy streaming path never touches it.
    let remote_server = Arc::new(RemoteServer::new(server.url, access_token));
    let blobs = soul_player_host::remote::fetch_index(&remote_server).expect("fetch_index");
    let cache_dir = tempfile::tempdir().expect("create download cache dir");
    let fetch: Arc<dyn MediaFetch> = Arc::new(DownloadCache {
        dir: cache_dir.path().to_path_buf(),
    });
    // No local sources (the handle was never pointed at a local folder), so
    // this rebuilds the exact aggregate `add_remote_source` swapped in: one
    // remote block at source 0, the same ids `views()` above returned.
    let remote_lib = Arc::new(RemoteLibrary::build(
        Vec::new(),
        vec![(remote_server, blobs)],
        fetch,
    ));

    let id = views[0].id;

    // `OwnedDecoder` is large by value (the boxed `AnyDecoder`/Vorbis
    // variants), a big-stack thread, same precaution
    // `soul_audio_desktop::decoder`'s own `open_track` tests take.
    std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(move || {
            let mut decoder = remote_lib
                .open_decoder(id)
                .expect("the remote track should open a STREAMING decoder");
            let mut buf = [0i32; 4096];
            let samples = decoder
                .decode_into(&mut buf)
                .expect("decoding the first block of the remote track should succeed");
            assert!(
                samples > 0,
                "expected a non-empty decoded block from the remote track"
            );
        })
        .expect("spawn decode thread")
        .join()
        .expect("decode thread panicked");

    // The happy streaming path never falls back to downloading the whole
    // file first, the cache directory should still be completely empty.
    let cache_is_empty = fs::read_dir(cache_dir.path())
        .map(|mut entries| entries.next().is_none())
        .unwrap_or(true);
    assert!(
        cache_is_empty,
        "playing the remote track via open_decoder must not have fallen back \
         to the download cache"
    );
}

/// `set_remote_enabled` toggles a connected remote off and back on, mirroring
/// the local-folder enable/disable toggle: the remote stays retained (it's
/// still in `sources()`, never disconnected, no network/keychain touched) but
/// while disabled its tracks drop out of `views()` and its `SourceStatus`
/// reports `enabled: false` with `track_count: 0`; re-enabling restores both
/// from the already-fetched blobs, with no re-fetch needed.
#[test]
fn remote_disable_drops_its_tracks_and_reenable_restores_them() {
    const FIXTURES: &[&str] = &["meta.aiff", "meta.caf", "meta.flac"];
    let server = start_server(FIXTURES);

    let handle = PlayerHandle::offline();
    let tokens = oauth_login(&server.url, "e2e", "pw");
    handle
        .add_remote_source_with_tokens(&server.url, tokens)
        .expect("add remote source: fetch the index, fold it into the library");

    assert_eq!(
        handle.views().len(),
        FIXTURES.len(),
        "sanity: the remote's tracks are in the library before any toggle"
    );
    let status = handle
        .sources()
        .into_iter()
        .find(|s| matches!(&s.kind, soul_player_host::SourceKind::Remote { url } if url == &server.url))
        .expect("the connected remote has a SourceStatus row");
    assert!(status.enabled, "a freshly-added remote starts enabled");
    assert_eq!(status.track_count, FIXTURES.len());

    // Disable: the remote stays configured, but its tracks leave the library.
    handle
        .set_remote_enabled(&server.url, false)
        .expect("set_remote_enabled(false) should succeed");
    assert!(
        handle.views().is_empty(),
        "a disabled remote's tracks must leave views()"
    );
    let disabled = handle
        .sources()
        .into_iter()
        .find(|s| matches!(&s.kind, soul_player_host::SourceKind::Remote { url } if url == &server.url))
        .expect("the remote still lists in sources() while disabled");
    assert!(
        !disabled.enabled,
        "sources() should reflect the disabled flag"
    );
    assert_eq!(
        disabled.track_count, 0,
        "a disabled remote reports 0 tracks, like a disabled local folder"
    );

    // Re-enable: the already-fetched blobs restore the tracks, no re-fetch.
    handle
        .set_remote_enabled(&server.url, true)
        .expect("set_remote_enabled(true) should succeed");
    assert_eq!(
        handle.views().len(),
        FIXTURES.len(),
        "re-enabling restores the remote's tracks to views()"
    );
    let reenabled = handle
        .sources()
        .into_iter()
        .find(|s| matches!(&s.kind, soul_player_host::SourceKind::Remote { url } if url == &server.url))
        .expect("the remote still lists in sources() once re-enabled");
    assert!(reenabled.enabled);
    assert_eq!(reenabled.track_count, FIXTURES.len());
}

/// Robustness: a remote that was online when connected can go OFFLINE later
/// (the server itself goes away) without being dropped from `sources()` or
/// losing its already-synced track count, only the health probe's `online`
/// flag (and the `available` mirror) changes. Proven against a REAL server
/// across two real `PlayerHandle::refresh_remote_health` probes, the second
/// one taken after the server's listener has actually closed, the UI-facing
/// counterpart of the title-bar health indicator flipping from healthy to
/// down as a remote drops out from under a live session, and the "never wipe
/// the library over a transient outage" rule `SourceStatus`'s own docs state
/// for a local root, now proven for a remote too.
#[test]
fn remote_health_flips_offline_after_the_server_goes_away_but_track_count_survives() {
    const FIXTURES: &[&str] = &["meta.aiff", "meta.caf", "meta.flac"];
    let server = start_server(FIXTURES);
    let url = server.url.clone();

    let handle = PlayerHandle::offline();
    let tokens = oauth_login(&url, "e2e", "pw");
    handle
        .add_remote_source_with_tokens(&url, tokens)
        .expect("add remote source: fetch the index, fold it into the library");

    let online_status = handle
        .refresh_remote_health()
        .into_iter()
        .find(|s| matches!(&s.kind, soul_player_host::SourceKind::Remote { url: u } if u == &url))
        .expect("the remote has a status row while its server is up");
    assert!(
        online_status
            .remote
            .as_ref()
            .expect("a remote's health is always Some")
            .online,
        "sanity: the probe reads online while the server is reachable"
    );
    assert_eq!(online_status.track_count, FIXTURES.len());

    // The server goes away entirely: dropping it tears down its tokio runtime
    // and closes its listener, so the next probe's connection attempt fails
    // outright rather than timing out.
    drop(server);

    let offline_status = handle
        .refresh_remote_health()
        .into_iter()
        .find(|s| matches!(&s.kind, soul_player_host::SourceKind::Remote { url: u } if u == &url))
        .expect("the remote STAYS listed once its server is gone");
    let health = offline_status
        .remote
        .as_ref()
        .expect("a remote's health is always Some, even offline");
    assert!(
        !health.online,
        "the probe reports offline once the server is actually gone"
    );
    assert!(
        !offline_status.available,
        "available mirrors the health probe for a remote"
    );
    assert_eq!(
        offline_status.track_count,
        FIXTURES.len(),
        "the already-synced track count must survive a health-only outage"
    );
    assert!(
        offline_status.enabled,
        "going offline must not touch the enabled flag"
    );
}

/// Dedup: calling `add_remote_source_with_tokens` twice for the SAME url
/// (e.g. a reconnect, or the user re-running the connect flow) must REPLACE
/// the existing `Inner::remotes` entry, never append a second one, pins the
/// `retain` fix in `add_remote_source_with_tokens`. Proven with a fresh
/// `Tokens` pair each time (a real second OAuth login), the way a real
/// reconnect would present tokens.
#[test]
fn remote_add_twice_same_url_replaces_not_duplicates() {
    const FIXTURES: &[&str] = &["meta.aiff", "meta.caf", "meta.flac"];
    let server = start_server(FIXTURES);

    let handle = PlayerHandle::offline();

    let first_tokens = oauth_login(&server.url, "e2e", "pw");
    handle
        .add_remote_source_with_tokens(&server.url, first_tokens)
        .expect("first add: fetch the index, fold it into the library");

    let second_tokens = oauth_login(&server.url, "e2e", "pw");
    handle
        .add_remote_source_with_tokens(&server.url, second_tokens)
        .expect("second add of the SAME url: should replace, not duplicate");

    let remotes: Vec<_> = handle
        .sources()
        .into_iter()
        .filter(|s| matches!(&s.kind, soul_player_host::SourceKind::Remote { url } if url == &server.url))
        .collect();
    assert_eq!(
        remotes.len(),
        1,
        "re-adding the same url must leave exactly one Remote source, got {remotes:?}"
    );

    let views = handle.views();
    assert_eq!(
        views.len(),
        FIXTURES.len(),
        "re-adding the same url must not double the aggregated track count, got {views:?}"
    );
}

/// Normalization: a url re-added with a trailing slash (`"{url}/"`) must
/// match the same server's already-retained entry (added without one), the
/// `trim_end_matches('/')` normalization `add_remote_source_with_tokens` and
/// `remove_remote_source`/`set_remote_enabled` share. Without it, the two
/// forms would be treated as different urls and the server would show up
/// twice.
#[test]
fn remote_add_with_trailing_slash_collapses_to_the_same_entry() {
    const FIXTURES: &[&str] = &["meta.aiff", "meta.caf", "meta.flac"];
    let server = start_server(FIXTURES);

    let handle = PlayerHandle::offline();

    let tokens = oauth_login(&server.url, "e2e", "pw");
    handle
        .add_remote_source_with_tokens(&server.url, tokens)
        .expect("first add (no trailing slash): fetch the index, fold it into the library");

    let trailing_slash_url = format!("{}/", server.url);
    let tokens_again = oauth_login(&server.url, "e2e", "pw");
    handle
        .add_remote_source_with_tokens(&trailing_slash_url, tokens_again)
        .expect("second add (trailing slash): should normalize onto the same entry");

    let remotes: Vec<_> = handle
        .sources()
        .into_iter()
        .filter(|s| matches!(&s.kind, soul_player_host::SourceKind::Remote { url } if url == &server.url))
        .collect();
    assert_eq!(
        remotes.len(),
        1,
        "a trailing-slash re-add must normalize onto the same Remote entry, got {remotes:?}"
    );

    let views = handle.views();
    assert_eq!(
        views.len(),
        FIXTURES.len(),
        "a trailing-slash re-add must not double the aggregated track count, got {views:?}"
    );
}

/// Regression (the "click Rescan and the remote shows 0 tracks" bug): the
/// Sources "Rescan" button reconciles the LOCAL folder set only (the remote
/// isn't a watched folder, `settings.rs`'s `rescan_button` filters to
/// `SourceKind::Local` before calling `set_folders`), but the shared
/// `rescan` tail it runs through swaps in a fresh local `Library` via
/// `set_library`, whose own doc comment notes it clears
/// `Inner::remote_library` because a fresh library's compound ids don't
/// match the old aggregate. Before the fix, nothing rebuilt that aggregate
/// afterward: the remote's tracks silently vanished from the returned
/// `WatchUpdate.views` and `remote_statuses` (reading the now-`None`
/// aggregate) reported the remote's `track_count` as 0, even though the
/// remote was still fully connected and healthy.
///
/// Pins the fix (`rescan_build` now calls `rebuild_remote_library`, the
/// same tail `add_remote_source` uses, before computing `views`): a rescan
/// over a local root, with a remote already connected, must keep the
/// remote's tracks in `views` (each still stamped with its
/// `remote_source`), report the remote's REAL non-zero `track_count`, carry
/// its live health, and list it exactly once.
#[test]
fn rescan_keeps_a_connected_remotes_tracks_and_live_health() {
    const FIXTURES: &[&str] = &["meta.aiff", "meta.caf", "meta.flac"];
    let server = start_server(FIXTURES);

    let handle = PlayerHandle::offline();
    let tokens = oauth_login(&server.url, "e2e", "pw");
    handle
        .add_remote_source_with_tokens(&server.url, tokens)
        .expect("add remote source: fetch the index, fold it into the library");
    assert_eq!(
        handle.views().len(),
        FIXTURES.len(),
        "sanity: the remote's tracks are in the library before any rescan"
    );

    // A local root, deliberately empty, the bug reproduces with or without
    // local tracks of its own; this isolates the assertion to whether the
    // REMOTE survives the reconcile.
    let local_root = tempfile::tempdir().expect("create local root");

    // Mirrors the Rescan button: ONLY local roots are passed to
    // `set_folders` (the remote's synthetic path is excluded, commit
    // b2fa8da), so this is exactly the "click Rescan" path.
    let update = handle
        .set_folders(&[local_root.path().to_path_buf()])
        .expect("set_folders (a rescan) must not drop the connected remote");

    let remotes: Vec<_> = update
        .sources
        .iter()
        .filter(|s| matches!(&s.kind, soul_player_host::SourceKind::Remote { url } if url == &server.url))
        .collect();
    assert_eq!(
        remotes.len(),
        1,
        "exactly one Remote entry after a rescan, no duplicate; got {remotes:?}"
    );
    let remote_status = remotes[0];
    assert!(
        remote_status.remote.is_some(),
        "the Remote entry must carry its health, not go back to None"
    );
    assert_eq!(
        remote_status.track_count,
        FIXTURES.len(),
        "a rescan must not zero out the remote's track_count, got {remote_status:?}"
    );

    // The aggregated views must still carry the remote's tracks, each
    // stamped with its remote_source, the "not local-only after a rescan"
    // half of the bug.
    let remote_views_in_update = update
        .views
        .iter()
        .filter(|v| v.remote_source.is_some())
        .count();
    assert_eq!(
        remote_views_in_update,
        FIXTURES.len(),
        "the remote's tracks must remain in WatchUpdate.views after a rescan, got {:?}",
        update.views
    );

    // The handle's own cached views (not just the just-returned WatchUpdate)
    // must agree, the whole point of restoring the aggregate is that every
    // reader of the live library, not just this one return value, sees it.
    assert_eq!(
        handle.views().len(),
        FIXTURES.len(),
        "handle.views() must still include the remote's tracks after the rescan"
    );
}

/// e2e: a remote track composes with the playlist durable-locator model and the
/// per-track source badge, end to end through the FULL OAuth login + HTTP sync.
/// Its locator (what a playlist entry stores) round-trips to the current id
/// while online (so the entry survives a reconnect), and resolves to None, the
/// playlist UI's greyed "unavailable" row, when the remote is disabled,
/// returning on re-enable. The integration-level counterpart to the host-unit
/// locator tests and the app-level greying e2e: the same universal
/// disabled-state, for a remote source, over the wire.
#[test]
fn remote_track_composes_with_a_playlist_locator_and_greys_when_disabled() {
    const FIXTURES: &[&str] = &["meta.aiff", "meta.caf", "meta.flac"];
    let server = start_server(FIXTURES);
    let handle = PlayerHandle::offline();
    let tokens = oauth_login(&server.url, "e2e", "pw");
    handle
        .add_remote_source_with_tokens(&server.url, tokens)
        .expect("add + sync the remote source over the wire");

    // Every synced track carries its source host (the per-track cloud badge data).
    let views = handle.views();
    assert_eq!(views.len(), FIXTURES.len(), "one view per synced fixture");
    assert!(
        views.iter().all(|v| v.remote_source.is_some()),
        "every synced remote track carries its source host for the badge"
    );

    // A remote track's durable locator (what a playlist entry stores) round-trips.
    let remote_id = views[0].id;
    let locator = handle
        .locator_of(remote_id)
        .expect("a remote track yields a durable playlist locator");
    assert_eq!(
        handle.resolve_locators(std::slice::from_ref(&locator)),
        vec![Some(remote_id)],
        "the remote locator round-trips while the source is online"
    );

    // Disabling the remote greys its playlist entry (resolve -> None); re-enable restores it.
    handle
        .set_remote_enabled(&server.url, false)
        .expect("disable the remote");
    assert_eq!(
        handle.resolve_locators(std::slice::from_ref(&locator)),
        vec![None],
        "a disabled remote's playlist entry resolves to None (greyed/unavailable)"
    );
    handle
        .set_remote_enabled(&server.url, true)
        .expect("re-enable the remote");
    assert_eq!(
        handle.resolve_locators(std::slice::from_ref(&locator)),
        vec![Some(remote_id)],
        "re-enabling the remote restores resolution"
    );
}

/// Regression (soul-player-ng#533): a connected remote album's cover must FETCH from the server.
/// Builds the `MediaStore` exactly as the app's `store_wrapper::rebind_library` does and requests
/// the remote album's `AlbumCover`. The bug: the store is built over the local+remote AGGREGATE
/// core library, so core's `retrieve` resolves `album_id_for(remote) = Some` and takes the LOCAL
/// `track_cover` branch (a `remote:{url}#i` sentinel path that fs-fails) instead of the remote
/// `fetch_cover` branch, leaving the cover blank. `arted.flac` carries an embedded PICTURE, so the
/// server's `/v0/thumb/.../cover` has a real cover to serve.
#[test]
fn remote_album_cover_fetches_from_the_server() {
    use std::time::{Duration, Instant};

    use soul_player_host::media::{
        DisplaySize, HostRemote, MediaConfig, MediaRequest, MediaStore, RemoteMediaSource,
    };

    let server = start_server(&["arted.flac"]);
    let handle = PlayerHandle::offline();
    let tokens = oauth_login(&server.url, "e2e", "pw");
    handle
        .add_remote_source_with_tokens(&server.url, tokens)
        .expect("add + sync the remote source over the wire");

    let views = handle.views();
    assert!(
        !views.is_empty(),
        "the remote track synced into the library"
    );
    let album = views[0]
        .album_ref
        .expect("a synced remote track carries a durable album_ref");

    // Build the media store the SAME way the app head does (store_wrapper::rebind_library).
    let core_lib = handle
        .core_library_local()
        .expect("a connected handle exposes a local core library");
    let remote: Arc<dyn RemoteMediaSource> = Arc::new(HostRemote::new(handle));
    let cache_dir = tempfile::tempdir().expect("cache dir");
    let custom_dir = tempfile::tempdir().expect("custom dir");
    let store = MediaStore::new(
        core_lib,
        remote,
        MediaConfig {
            cache_dir: cache_dir.path().to_path_buf(),
            custom_dir: custom_dir.path().to_path_buf(),
            mem_budget: 64 * 1024 * 1024,
            workers: 2,
        },
    );

    let req = MediaRequest::AlbumCover {
        source_uid: album.source_uid,
        album_uid: album.album_uid,
    };
    let want = DisplaySize {
        px: 256.0,
        scale: 1.0,
    };

    // The fetch is async (HTTP); request, then pump until the full tier lands or a timeout.
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut frame = store.get(req.clone(), want);
    while frame.full.is_none() && Instant::now() < deadline {
        for _ in &store.pump() {}
        std::thread::sleep(Duration::from_millis(10));
        frame = store.get(req.clone(), want);
    }
    assert!(
        frame.full.is_some(),
        "a connected remote album cover must FETCH from the server and decode, not resolve to a \
         blank local sentinel path"
    );
}
