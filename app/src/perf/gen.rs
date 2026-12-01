//! Synthetic load generators shared by the scale/profiling benches across the
//! crate (`main.rs`'s `bench_*` tests, `views::albums`'s
//! `bench_grouping_at_scale`, and later perf-suite benches). Moved here
//! verbatim from their old homes (`main.rs`'s and `views::albums`'s
//! `#[cfg(test)] mod tests`) so every bench builds its synthetic library the
//! same way instead of each drifting its own near-duplicate.

use soul_player_host::TrackView;

/// `n` synthetic tracks with a realistic fan-out (~12 tracks/album, ~8 albums/
/// artist, 10 genres), the library shape the scale profiling and guard tests build on.
pub(crate) fn synth_tracks(n: u32) -> Vec<TrackView> {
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

/// One synthetic track for the albums-grouping tests/benches: a fixed-length
/// track with the given artist/album (and the matching `test_album_key`), the
/// handful of fields `group_albums` reads left at a sane default.
pub(crate) fn atv(id: u32, artist: &str, album: &str) -> TrackView {
    TrackView {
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

/// A realistic library of `n` tracks: ~12 tracks per album, ~8 albums per
/// artist, so grouping produces a believable album/artist fan-out.
pub(crate) fn synth_library(n: u32) -> Vec<TrackView> {
    (0..n)
        .map(|i| {
            let album_idx = i / 12;
            let artist_idx = album_idx / 8;
            atv(
                i,
                &format!("Artist {artist_idx}"),
                &format!("Album {album_idx}"),
            )
        })
        .collect()
}
