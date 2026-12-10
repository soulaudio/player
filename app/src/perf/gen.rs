//! Synthetic load generators shared by the scale/profiling benches across the
//! crate (`main.rs`'s `bench_*` tests, `views::albums`'s
//! `bench_grouping_at_scale`, and later perf-suite benches). Moved here
//! verbatim from their old homes (`main.rs`'s and `views::albums`'s
//! `#[cfg(test)] mod tests`) so every bench builds its synthetic library the
//! same way instead of each drifting its own near-duplicate.

use soul_player_host::{ImageFormat, SideKind, SideRole, SideView, TrackView};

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

/// A synthetic scan album's RAW `SideView` listing, the metadata shape
/// `crate::scans::build_scan_model` consumes (lifted from the old release-bench module's old
/// `bench_scan_grid_dedup`'s `mk` closure). Every scan shares the same `dims` (the
/// realistic shape: a whole album's scans come off one scanner/camera at one
/// resolution) but gets a DISTINCT `size` per `k` (`5_000_000 + k`), so no two
/// UNIQUE scans ever alias on the content-dedup's `(size, dims)` fallback; every
/// scan's `content_key` is `0` (a local scan computes none, so dedup falls back to
/// `(size, dims)` corroborated by basename -- the shape `build_scan_model`'s dedup
/// actually exercises, never the exact-hash fast path).
///
/// `dup == true` additionally emits, for EACH of the `n_scans`, a byte-identical
/// `Disc 1 -` copy (same `size` + `dims`, a basename that normalizes to the same
/// stem via the `Disc <digits> - ` strip `crate::scans` dedup corroborates with):
/// the real-library duplicate shape (a plain file and its disc-prefixed copy),
/// which `build_scan_model` must collapse back to `n_scans` single-disc survivors.
/// `dup == false` emits exactly `n_scans` distinct scans, no duplicates.
pub(crate) fn synth_scan_album(n_scans: u32, dims: (u16, u16), dup: bool) -> Vec<SideView> {
    let (w, h) = dims;
    let mk = |index: u32, disc: u8, name: String, size: u64| SideView {
        index,
        kind: SideKind::Image,
        role: SideRole::Booklet,
        disc,
        format: Some(ImageFormat::Jxl),
        width: w,
        height: h,
        name,
        content_key: 0, // a local scan computes none; dedup falls back to (size, dims)
        size,
        mtime_s: 0,
    };
    let mut views = Vec::with_capacity(if dup { 2 } else { 1 } * n_scans as usize);
    for k in 0..n_scans {
        let size = 5_000_000 + u64::from(k);
        if dup {
            views.push(mk(2 * k, 0, format!("booklet ({k}).jxl"), size));
            views.push(mk(
                2 * k + 1,
                1,
                format!("Disc 1 - booklet ({k}).jxl"),
                size,
            ));
        } else {
            views.push(mk(k, 0, format!("booklet ({k}).jxl"), size));
        }
    }
    views
}
