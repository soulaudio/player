//! Library import: copy a source music tree onto the device's (writable) drive, and
//! for each album cover also write an e-ink rendering of it for the device's panel.
//!
//! The device enumerates as a read-write USB mass-storage drive (firmware WRITE(10),
//! #102 Phase 1b), so importing a library is, at bottom, a file-tree copy to that
//! drive. The value the player adds on top is the cover transform: album art is
//! decoded + grayscale-quantized for the e-ink panel and written next to the copy as a
//! compact `.eink` file. The decode (ADR 0003's single decoder) lives in
//! `crate::media::eink_export`; this module only walks, copies, and calls it, so it
//! names no image decoder and stays testable with plain byte fixtures.
#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

/// Cover-art basenames (without extension) the import recognises, lowercased. These
/// are the conventional "folder image" names embedded music players already use.
const COVER_STEMS: &[&str] = &["cover", "folder", "front", "album"];
/// Image extensions the app's decoder handles that we will transform for e-ink.
const COVER_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif", "bmp"];

/// What an import did, for the dialog's summary line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ImportSummary {
    /// Files freshly copied to the device this run.
    pub(crate) files: usize,
    /// Files already present (same size) and skipped, i.e. a resumed/repeat import.
    pub(crate) skipped: usize,
    /// Album covers with an `.eink` rendering on the device (rendered now or already
    /// present).
    pub(crate) covers: usize,
    /// Playlists written to the device as `.m3u8` (0 unless the toggle was on).
    pub(crate) playlists: usize,
    /// Files removed from the device by a mirror sync (0 unless mirror was on).
    pub(crate) removed: usize,
    /// Total bytes the selection occupies on the device (copied plus skipped).
    pub(crate) bytes: u64,
}

/// A pre-import comparison of a planned copy list against what is already on the
/// device: how much is new (would be copied) versus already present (would be skipped).
/// Non-destructive: it only stats, never deletes, and uses the SAME size check
/// `copy_items` uses to skip, so the preview matches what the import will actually do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ImportDiff {
    /// Files not yet on the device (or present at a different size): would be copied.
    pub(crate) new_files: usize,
    /// Bytes those new files would transfer.
    pub(crate) new_bytes: u64,
    /// Files already on the device at the right size: would be skipped.
    pub(crate) present_files: usize,
    /// Bytes already on the device (would be skipped).
    pub(crate) present_bytes: u64,
    /// Manifest-recorded files no longer in the selection: a mirror sync would remove
    /// them. Conservative (excludes `.m3u8`); 0 when no prior manifest exists.
    pub(crate) extra_files: usize,
    /// Bytes those removable files occupy.
    pub(crate) extra_bytes: u64,
}

/// Classify a planned copy list against the device without copying: each item is
/// "present" when its destination already holds a file of the same source size (the
/// rule [`copy_items`] uses to skip on a resume), else "new". Stats only, so a temp
/// tree exercises it; never writes or deletes. A source that has vanished is ignored.
pub(crate) fn diff_items(items: &[CopyItem]) -> ImportDiff {
    let mut d = ImportDiff::default();
    for item in items {
        let Ok(meta) = std::fs::metadata(&item.src) else {
            continue;
        };
        let src_len = meta.len();
        if std::fs::metadata(&item.dest).map(|m| m.len()).ok() == Some(src_len) {
            d.present_files += 1;
            d.present_bytes += src_len;
        } else {
            d.new_files += 1;
            d.new_bytes += src_len;
        }
    }
    d
}

/// Progress of an import, streamed to the dialog over an mpsc channel (mirrors the
/// firmware flash's `FlashProgress`). `Copying` carries both a file count (for a human
/// "12 / 48 files" line) and a byte count (for a smooth determinate bar), since files
/// vary wildly in size.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ImportProgress {
    /// Walking + sizing the job (stat each source), before any bytes move.
    Scanning,
    /// Copying: `done_files` of `total_files`, `done_bytes` of `total_bytes`.
    Copying {
        /// Files finished (copied or skipped) so far.
        done_files: usize,
        /// Files in the job.
        total_files: usize,
        /// Bytes finished so far (the bar's numerator).
        done_bytes: u64,
        /// Total bytes in the job (the bar's denominator).
        total_bytes: u64,
    },
    /// Finished, with the summary.
    Done(ImportSummary),
}

/// Temp-file suffix for an in-progress copy; the real file appears only on the atomic
/// rename once the copy completes, so an interrupted import never leaves a truncated
/// file that a resumed run would mistake for finished.
const PART_SUFFIX: &str = "soulpart";
/// Copy buffer size for the chunked device copy. The SD-write benchmark
/// (`soul_player_host::hardware::sd_write_benchmark`) measured the device as the
/// bottleneck (USB Full-Speed, ~0.27 MB/s, firmware MSC-bound), so the host buffer
/// size makes no measurable difference (256K / 1M / 4M all tie) and this chunked loop
/// matches or beats `std::fs::copy` while still yielding byte progress. 1 MiB is a
/// comfortable sequential size with headroom if the device link ever gets faster.
const COPY_BUF: usize = 1 << 20;
/// Emit a progress event at most this often (bytes) so a fast link does not flood the
/// UI channel with updates no one can see.
const REPORT_EVERY: u64 = 1 << 20;

/// A planned copy: one source file and its destination under the device root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CopyItem {
    /// Absolute source path.
    pub(crate) src: PathBuf,
    /// Absolute destination path (device root + the source-relative path).
    pub(crate) dest: PathBuf,
    /// Whether this file is a recognised album cover (gets an `.eink` sibling).
    pub(crate) is_cover: bool,
}

/// Walk `src` into a flat copy list rooted at `dest`, preserving the relative layout.
/// It reads directory entries but transforms no bytes, so a temp tree exercises it in
/// a unit test. Directories are created by [`run`]; this only enumerates files.
pub(crate) fn plan(src: &Path, dest: &Path) -> io::Result<Vec<CopyItem>> {
    let mut out = Vec::new();
    plan_into(src, src, dest, &mut out)?;
    out.sort_by(|a, b| a.dest.cmp(&b.dest));
    Ok(out)
}

fn plan_into(root: &Path, dir: &Path, dest_root: &Path, out: &mut Vec<CopyItem>) -> io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let ty = entry.file_type()?;
        if ty.is_dir() {
            plan_into(root, &path, dest_root, out)?;
        } else if ty.is_file() {
            let rel = path.strip_prefix(root).unwrap_or(&path);
            out.push(CopyItem {
                is_cover: is_cover(&path),
                dest: dest_root.join(rel),
                src: path,
            });
        }
    }
    Ok(())
}

/// Whether `path`'s name is a recognised album cover (by stem and extension).
fn is_cover(path: &Path) -> bool {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase);
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase);
    match (stem, ext) {
        (Some(stem), Some(ext)) => {
            COVER_STEMS.contains(&stem.as_str()) && COVER_EXTS.contains(&ext.as_str())
        }
        _ => false,
    }
}

/// The `.eink` sibling path for a cover copy (same path, extension replaced).
fn eink_path(dest: &Path) -> PathBuf {
    dest.with_extension("eink")
}

/// Import the music tree under `src` onto the device root `dest`, copying every file
/// and writing an `.eink` rendering next to each recognised cover. Blocking: run on a
/// worker thread. Streams [`ImportProgress`] to `report`.
pub(crate) fn run(
    src: &Path,
    dest: &Path,
    mut report: impl FnMut(ImportProgress),
) -> io::Result<ImportSummary> {
    report(ImportProgress::Scanning);
    let items = plan(src, dest)?;
    copy_items(&items, report)
}

/// Copy a prepared list of items to the device, writing an `.eink` rendering next to
/// each cover. Shared by the folder walk ([`run`]) and the library import (which builds
/// its items with [`plan_tracks`]). Streams byte-accurate [`ImportProgress`].
///
/// Robust + resumable: each file is sized first (so the bar has a real denominator),
/// copied through a `.soulpart` temp then atomically renamed into place, and any file
/// already on the device at the right size is skipped. So an import interrupted by an
/// unplug, a crash, or a cancel can simply be run again: finished files are skipped and
/// it continues from where it stopped, never leaving a half-written file behind.
pub(crate) fn copy_items(
    items: &[CopyItem],
    mut report: impl FnMut(ImportProgress),
) -> io::Result<ImportSummary> {
    // Size the job up front: stat every source. A source that vanished since planning
    // is dropped (not an error); the survivors define the file + byte totals so the
    // progress bar is honest from the first byte.
    let mut sized: Vec<(&CopyItem, u64)> = Vec::with_capacity(items.len());
    let mut total_bytes = 0u64;
    for item in items {
        if let Ok(meta) = std::fs::metadata(&item.src) {
            total_bytes += meta.len();
            sized.push((item, meta.len()));
        }
    }
    let total_files = sized.len();

    let mut summary = ImportSummary::default();
    let mut done_bytes = 0u64;
    for (i, (item, src_len)) in sized.iter().enumerate() {
        if let Some(parent) = item.dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // Resume: a destination already holding a file of the same size is treated as
        // copied and skipped. Size-only (like rsync's `--size-only`): fast and robust
        // for a one-way library push to a FAT device, whose mtime resolution is coarse.
        if std::fs::metadata(&item.dest).map(|m| m.len()).ok() == Some(*src_len) {
            summary.skipped += 1;
            done_bytes += *src_len;
        } else {
            copy_one(&item.src, &item.dest, &mut done_bytes, &mut |done_bytes| {
                report(ImportProgress::Copying {
                    done_files: i,
                    total_files,
                    done_bytes,
                    total_bytes,
                });
            })?;
            summary.files += 1;
        }
        summary.bytes += *src_len;

        // Covers get an e-ink sibling; (re)generate it if missing so a resumed or
        // repeat import still ends with every decodable cover rendered. An undecodable
        // cover is still copied as a plain file, it just gets no rendering.
        if item.is_cover {
            let eink = eink_path(&item.dest);
            if eink.exists() || render_eink(&item.src, &eink) {
                summary.covers += 1;
            }
        }
        report(ImportProgress::Copying {
            done_files: i + 1,
            total_files,
            done_bytes,
            total_bytes,
        });
    }

    report(ImportProgress::Done(summary));
    Ok(summary)
}

/// Copy one file to `dest` through a sibling `.soulpart` temp then an atomic rename, so
/// an interrupted copy never publishes a truncated file. Streams the running overall
/// byte total to `on_bytes` as the copy progresses (throttled to [`REPORT_EVERY`]), and
/// leaves `*done_bytes` advanced by the file's size on success.
fn copy_one(
    src: &Path,
    dest: &Path,
    done_bytes: &mut u64,
    on_bytes: &mut dyn FnMut(u64),
) -> io::Result<()> {
    use std::io::{Read, Write};
    let tmp = part_path(dest);
    let mut reader = std::fs::File::open(src)?;
    let mut writer = io::BufWriter::with_capacity(COPY_BUF, std::fs::File::create(&tmp)?);
    let mut buf = vec![0u8; COPY_BUF];
    let base = *done_bytes;
    let mut since_report = 0u64;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        writer.write_all(&buf[..n])?;
        *done_bytes += n as u64;
        since_report += n as u64;
        if since_report >= REPORT_EVERY {
            since_report = 0;
            on_bytes(*done_bytes);
        }
    }
    writer.flush()?;
    drop(writer);
    // Publish atomically. `std::fs::rename` replaces an existing destination on Windows
    // (MOVEFILE_REPLACE_EXISTING) and is atomic within a volume, so a reader never sees
    // a partial file and a resumed run sees either the whole file or nothing.
    if let Err(e) = std::fs::rename(&tmp, dest) {
        let _ = std::fs::remove_file(&tmp);
        *done_bytes = base;
        return Err(e);
    }
    Ok(())
}

/// The `.soulpart` temp path for a destination (`track.flac` -> `track.flac.soulpart`),
/// appended (not extension-replaced) so two files that share a stem can't collide.
fn part_path(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().unwrap_or_default().to_os_string();
    name.push(".");
    name.push(PART_SUFFIX);
    dest.with_file_name(name)
}

/// Decode `src`'s image and write its e-ink rendering to `eink`. Best-effort: returns
/// `false` if the image can't be decoded (ADR 0003's single decoder) or the write fails.
fn render_eink(src: &Path, eink: &Path) -> bool {
    std::fs::read(src)
        .ok()
        .and_then(|data| crate::media::eink_export::eink_blob(&data))
        .is_some_and(|blob| std::fs::write(eink, blob).is_ok())
}

/// One library track to import: its source file, plus the artist/album the device
/// layout groups it under (from the player's library, so no tag re-read here).
#[derive(Clone, Debug)]
pub(crate) struct TrackSource {
    /// Absolute source file path (from `PlayerHandle::paths_of`).
    pub(crate) src: PathBuf,
    /// Track artist, for the `Artist/Album/` layout. `None` -> "Unknown Artist".
    pub(crate) artist: Option<String>,
    /// Album title, for the layout. `None` -> "Unknown Album".
    pub(crate) album: Option<String>,
}

/// Plan the copy list for a library import: each track lands at
/// `{dest}/{Artist}/{Album}/{filename}`, and the first track of each album also pulls
/// in a cover image found in that track's source folder (so the e-ink rendering gets
/// written). Pure over the inputs (it only probes the source dirs for a cover), so a
/// temp tree exercises it.
pub(crate) fn plan_tracks(tracks: &[TrackSource], dest: &Path) -> Vec<CopyItem> {
    let mut items = Vec::new();
    let mut albums_with_cover: std::collections::BTreeSet<PathBuf> =
        std::collections::BTreeSet::new();
    for t in tracks {
        let Some(name) = t.src.file_name() else {
            continue;
        };
        let album_rel = Path::new(&sanitize(t.artist.as_deref(), "Unknown Artist"))
            .join(sanitize(t.album.as_deref(), "Unknown Album"));
        let album_dest = dest.join(&album_rel);
        items.push(CopyItem {
            src: t.src.clone(),
            dest: album_dest.join(name),
            is_cover: false,
        });
        // Once per album, copy a cover image from the track's source folder.
        if albums_with_cover.insert(album_dest.clone())
            && let Some(src_dir) = t.src.parent()
            && let Some(cover) = find_cover(src_dir)
            && let Some(cover_name) = cover.file_name()
        {
            items.push(CopyItem {
                dest: album_dest.join(cover_name),
                src: cover,
                is_cover: true,
            });
        }
    }
    items
}

/// A filesystem-safe folder name from an optional tag, falling back to `fallback`.
/// Replaces the characters FAT/exFAT forbid with `_` and trims trailing dots/spaces.
fn sanitize(name: Option<&str>, fallback: &str) -> String {
    let raw = name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback);
    let cleaned: String = raw
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if (c as u32) < 0x20 => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim_end_matches([' ', '.']);
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// A recognised cover image in `dir`, if any (same names/extensions as [`is_cover`]).
fn find_cover(dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    entries
        .flatten()
        .map(|e| e.path())
        .find(|p| p.is_file() && is_cover(p))
}

/// The device-relative path (forward slashes, root-relative) where [`plan_tracks`]
/// places a track: `{Artist}/{Album}/{filename}`, sanitized for FAT the same way. Used
/// to write playlist entries that point at the imported files. `None` if the source has
/// no usable file name. Keep the layout in sync with [`plan_tracks`].
pub(crate) fn device_rel_path(t: &TrackSource) -> Option<String> {
    let name = t.src.file_name()?.to_str()?;
    Some(format!(
        "{}/{}/{}",
        sanitize(t.artist.as_deref(), "Unknown Artist"),
        sanitize(t.album.as_deref(), "Unknown Album"),
        name
    ))
}

/// One entry in a device playlist: the track's device-relative path plus the `#EXTINF`
/// metadata (duration in whole seconds, `-1` when unknown, and `Artist - Title`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct M3uEntry {
    /// Root-relative, forward-slash path to the imported track.
    pub(crate) rel_path: String,
    /// Track length in whole seconds, or `-1` when unknown.
    pub(crate) duration_secs: i64,
    /// Track artist, for the `#EXTINF` display line.
    pub(crate) artist: String,
    /// Track title, for the `#EXTINF` display line.
    pub(crate) title: String,
}

/// Render an Extended M3U (`.m3u8`, UTF-8) playlist: an `#EXTM3U` header then an
/// `#EXTINF` + path line per entry. Paths are root-relative with forward slashes, so a
/// portable player on the device resolves them against the imported Artist/Album/file
/// layout when the playlist file sits at the device root.
pub(crate) fn playlist_m3u8(entries: &[M3uEntry]) -> String {
    let mut out = String::from("#EXTM3U\n");
    for e in entries {
        out.push_str(&format!(
            "#EXTINF:{},{} - {}\n{}\n",
            e.duration_secs, e.artist, e.title, e.rel_path
        ));
    }
    out
}

/// Write each playlist as `{name}.m3u8` at the device root, keeping only entries whose
/// target file is actually on the device now (so a playlist never points at a track the
/// user did not import). Returns how many non-empty playlists were written. Best-effort:
/// a playlist with no on-device tracks is skipped, and a write failure skips that one.
pub(crate) fn write_playlists(drive: &Path, playlists: &[(String, Vec<M3uEntry>)]) -> usize {
    let mut written = 0;
    for (name, entries) in playlists {
        let present: Vec<M3uEntry> = entries
            .iter()
            .filter(|e| drive.join(&e.rel_path).exists())
            .cloned()
            .collect();
        if present.is_empty() {
            continue;
        }
        let file = drive.join(format!("{}.m3u8", sanitize(Some(name), "Playlist")));
        if std::fs::write(&file, playlist_m3u8(&present)).is_ok() {
            written += 1;
        }
    }
    written
}

/// Name of the import's bookkeeping file at the device root: a newline-delimited list
/// of the device-relative paths THIS importer has written. It lets a sync mirror prune
/// safely, removing only files we placed and never the user's own, without needing a
/// device-side index. A dotfile the firmware ignores as an unknown file.
const MANIFEST_NAME: &str = ".soul-import.manifest";

/// The device-relative path (forward slashes) of an absolute destination under `drive`,
/// the form the manifest and playlists use. `None` if `dest` is not under `drive`.
fn rel_of(dest: &Path, drive: &Path) -> Option<String> {
    let rel = dest.strip_prefix(drive).ok()?;
    Some(
        rel.components()
            .filter_map(|c| c.as_os_str().to_str())
            .collect::<Vec<_>>()
            .join("/"),
    )
}

/// The device-relative paths the import manages for the current selection: every copied
/// file, each cover's `.eink` sibling that exists, and each playlist `.m3u8` that exists.
/// This is the manifest content after an import, and the `keep` set a mirror prunes
/// against. Stats the device for the sibling/playlist files, so call it post-copy.
pub(crate) fn managed_paths(
    items: &[CopyItem],
    drive: &Path,
    playlists: &[(String, Vec<M3uEntry>)],
) -> BTreeSet<String> {
    let mut set = BTreeSet::new();
    for item in items {
        if let Some(rel) = rel_of(&item.dest, drive) {
            set.insert(rel);
        }
        if item.is_cover {
            let eink = eink_path(&item.dest);
            if eink.exists()
                && let Some(rel) = rel_of(&eink, drive)
            {
                set.insert(rel);
            }
        }
    }
    for (name, _) in playlists {
        let file = drive.join(format!("{}.m3u8", sanitize(Some(name), "Playlist")));
        if file.exists()
            && let Some(rel) = rel_of(&file, drive)
        {
            set.insert(rel);
        }
    }
    set
}

/// Count the manifest-recorded files that a mirror would remove for a given `keep` set
/// (manifest entries not kept), with their byte total. Conservative: `.m3u8` playlists
/// are never counted here (the preview does not know the current playlist set), so this
/// never over-reports a file the import would keep. Returns `(files, bytes)`.
pub(crate) fn preview_extras(
    drive: &Path,
    manifest: &BTreeSet<String>,
    keep: &BTreeSet<String>,
) -> (usize, u64) {
    let (mut files, mut bytes) = (0usize, 0u64);
    for rel in manifest.difference(keep) {
        if rel.ends_with(".m3u8") {
            continue;
        }
        if let Ok(meta) = std::fs::metadata(drive.join(rel)) {
            files += 1;
            bytes += meta.len();
        }
    }
    (files, bytes)
}

/// Read the import manifest at `drive`: the device-relative paths a previous import
/// recorded. Missing or unreadable yields an empty set (a first import).
pub(crate) fn read_manifest(drive: &Path) -> BTreeSet<String> {
    let Ok(body) = std::fs::read_to_string(drive.join(MANIFEST_NAME)) else {
        return BTreeSet::new();
    };
    body.lines()
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Write the import manifest (sorted, newline-delimited) at `drive`. Best-effort.
pub(crate) fn write_manifest(drive: &Path, paths: &BTreeSet<String>) -> io::Result<()> {
    let body: String = paths.iter().map(|p| format!("{p}\n")).collect();
    std::fs::write(drive.join(MANIFEST_NAME), body)
}

/// Mirror: delete every manifest-listed file under `drive` that is NOT in `keep` (the
/// device-relative paths the current selection manages), pruning now-empty parent
/// directories too. Returns `(files_removed, bytes_removed)`. Only ever touches files
/// THIS importer recorded in the manifest, so the user's own files on the device are
/// never removed. The caller then rewrites the manifest to `keep`.
pub(crate) fn prune_extras(
    drive: &Path,
    manifest: &BTreeSet<String>,
    keep: &BTreeSet<String>,
) -> (usize, u64) {
    let (mut files, mut bytes) = (0usize, 0u64);
    for rel in manifest.difference(keep) {
        let path = drive.join(rel);
        let len = std::fs::metadata(&path).map_or(0, |m| m.len());
        if std::fs::remove_file(&path).is_ok() {
            files += 1;
            bytes += len;
            remove_empty_dirs_up(drive, &path);
        }
    }
    (files, bytes)
}

/// Remove now-empty directories from `file`'s parent up toward (but never including)
/// `drive`, stopping at the first non-empty or non-removable one.
fn remove_empty_dirs_up(drive: &Path, file: &Path) {
    let mut dir = file.parent();
    while let Some(d) = dir {
        if d == drive || !d.starts_with(drive) || std::fs::remove_dir(d).is_err() {
            break;
        }
        dir = d.parent();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn plan_mirrors_the_tree_and_flags_covers() {
        let tmp = std::env::temp_dir().join(format!("soul-import-plan-{}", std::process::id()));
        let src = tmp.join("src");
        let dest = tmp.join("dest");
        write(&src.join("Artist/Album/01.flac"), b"flac");
        write(&src.join("Artist/Album/cover.jpg"), b"notreallyjpg");
        write(&src.join("Artist/Album/notes.txt"), b"txt");

        let items = plan(&src, &dest).unwrap();
        assert_eq!(items.len(), 3);
        let cover = items.iter().find(|i| i.is_cover).expect("cover flagged");
        assert_eq!(cover.dest, dest.join("Artist/Album/cover.jpg"));
        assert_eq!(items.iter().filter(|i| i.is_cover).count(), 1);
        assert!(
            items
                .iter()
                .any(|i| i.dest.ends_with("01.flac") && !i.is_cover)
        );
        std::fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn run_copies_the_tree_and_renders_a_cover() {
        let tmp = std::env::temp_dir().join(format!("soul-import-run-{}", std::process::id()));
        let src = tmp.join("src");
        let dest = tmp.join("dest");
        write(&src.join("A/Album/01.flac"), b"the-audio");
        write(
            &src.join("A/Album/cover.png"),
            &crate::media::eink_export::tiny_cover_png(),
        );

        let mut last = None;
        let summary = run(&src, &dest, |p| last = Some(p)).unwrap();
        assert_eq!(summary.files, 2);
        assert_eq!(summary.covers, 1);
        // The audio and the cover were copied verbatim.
        assert_eq!(
            std::fs::read(dest.join("A/Album/01.flac")).unwrap(),
            b"the-audio"
        );
        // The e-ink rendering sits next to the cover.
        let eink = dest.join("A/Album/cover.eink");
        assert!(eink.exists(), "eink sibling written");
        assert!(
            std::fs::read(&eink)
                .unwrap()
                .starts_with(crate::media::eink_export::EINK_MAGIC)
        );
        assert_eq!(last, Some(ImportProgress::Done(summary)));
        std::fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    #[ignore = "needs the Listener mounted as a writable drive (set SOUL_IMPORT_DRIVE, default F:\\)"]
    fn imports_a_small_library_to_the_real_device() {
        let drive = std::env::var("SOUL_IMPORT_DRIVE").unwrap_or_else(|_| "F:\\".into());
        let dest = Path::new(&drive).join("soul-import-e2e");
        let src = std::env::temp_dir().join(format!("soul-import-e2e-src-{}", std::process::id()));
        write(&src.join("Artist/Album/track.flac"), b"audio-bytes");
        write(
            &src.join("Artist/Album/cover.png"),
            &crate::media::eink_export::tiny_cover_png(),
        );

        let summary = run(&src, &dest, |_| {}).expect("import to the device");
        assert_eq!(summary.files, 2);
        assert_eq!(summary.covers, 1);
        // Read it back off the device: the audio verbatim, and an e-ink cover sibling.
        assert_eq!(
            std::fs::read(dest.join("Artist/Album/track.flac")).unwrap(),
            b"audio-bytes"
        );
        assert!(dest.join("Artist/Album/cover.eink").exists());

        // Resume: a second run over the same device destination copies nothing and
        // skips both files (idempotent), leaving no `.soulpart` temp behind.
        let again = run(&src, &dest, |_| {}).expect("re-import to the device");
        assert_eq!(again.files, 0, "a repeat import re-copies nothing");
        assert_eq!(again.skipped, 2, "both files already present");
        assert!(
            !dest.join("Artist/Album/track.flac.soulpart").exists(),
            "no leftover temp file"
        );

        std::fs::remove_dir_all(&dest).ok();
        std::fs::remove_dir_all(&src).ok();
    }

    #[test]
    fn skips_files_already_present_on_resume() {
        let tmp = std::env::temp_dir().join(format!("soul-import-resume-{}", std::process::id()));
        let src = tmp.join("src");
        let dest = tmp.join("dest");
        write(&src.join("A/Album/01.flac"), b"first");
        write(&src.join("A/Album/02.flac"), b"second");

        let first = run(&src, &dest, |_| {}).unwrap();
        assert_eq!(first.files, 2);
        assert_eq!(first.skipped, 0);

        // A second import over the same destination is a no-op copy: both skipped.
        let second = run(&src, &dest, |_| {}).unwrap();
        assert_eq!(second.files, 0, "nothing re-copied");
        assert_eq!(second.skipped, 2, "both already present");
        assert_eq!(
            first.bytes, second.bytes,
            "byte total stable across a resume"
        );
        std::fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn a_wrong_sized_destination_is_recopied_not_skipped() {
        let tmp = std::env::temp_dir().join(format!("soul-import-partial-{}", std::process::id()));
        let src = tmp.join("src");
        let dest = tmp.join("dest");
        write(&src.join("x.flac"), b"the full correct contents");
        // An earlier interrupted copy left a short, wrong-sized file in place.
        write(&dest.join("x.flac"), b"short");

        let summary = run(&src, &dest, |_| {}).unwrap();
        assert_eq!(summary.files, 1, "the mismatched file is re-copied");
        assert_eq!(summary.skipped, 0);
        assert_eq!(
            std::fs::read(dest.join("x.flac")).unwrap(),
            b"the full correct contents"
        );
        std::fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn reports_monotonic_byte_progress_to_the_total() {
        let tmp = std::env::temp_dir().join(format!("soul-import-bytes-{}", std::process::id()));
        let src = tmp.join("src");
        let dest = tmp.join("dest");
        write(&src.join("a.bin"), &vec![1u8; 3000]);
        write(&src.join("b.bin"), &vec![2u8; 5000]);

        let mut events = Vec::new();
        let summary = run(&src, &dest, |p| events.push(p)).unwrap();

        // Every Copying event stays within [0, total] and never goes backwards; the
        // last one reaches the total, and Done carries the summary.
        let mut last_done = 0u64;
        let mut total_seen = 0u64;
        let mut saw_copying = false;
        for e in &events {
            if let ImportProgress::Copying {
                done_bytes,
                total_bytes,
                ..
            } = e
            {
                saw_copying = true;
                assert!(*done_bytes <= *total_bytes, "done exceeded total");
                assert!(*done_bytes >= last_done, "byte progress went backwards");
                last_done = *done_bytes;
                total_seen = *total_bytes;
            }
        }
        assert!(saw_copying, "at least one Copying event");
        assert_eq!(total_seen, 8000, "total = 3000 + 5000");
        assert_eq!(last_done, 8000, "progress reaches the total");
        assert_eq!(events.last(), Some(&ImportProgress::Done(summary)));
        std::fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn diff_items_counts_new_vs_present_by_size() {
        let tmp = std::env::temp_dir().join(format!("soul-import-diff-{}", std::process::id()));
        let src = tmp.join("src");
        let dest = tmp.join("dest");
        write(&src.join("a.flac"), b"aaaa"); // 4 bytes
        write(&src.join("b.flac"), b"bbbbbb"); // 6 bytes
        write(&src.join("c.flac"), b"cc"); // 2 bytes
        // a: already on device at the SAME size -> present; b: present but WRONG size ->
        // new; c: absent -> new. Mirrors copy_items' size-only skip rule.
        write(&dest.join("a.flac"), b"xxxx"); // 4 bytes
        write(&dest.join("b.flac"), b"zz"); // 2 bytes (mismatch)

        let items = plan(&src, &dest).unwrap();
        let d = diff_items(&items);
        assert_eq!(d.present_files, 1, "only a.flac matches on size");
        assert_eq!(d.present_bytes, 4);
        assert_eq!(d.new_files, 2, "b.flac (wrong size) + c.flac (absent)");
        assert_eq!(d.new_bytes, 6 + 2);
        std::fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn a_cover_that_does_not_decode_is_still_copied() {
        let tmp = std::env::temp_dir().join(format!("soul-import-bad-{}", std::process::id()));
        let src = tmp.join("src");
        let dest = tmp.join("dest");
        write(&src.join("cover.jpg"), b"not a real jpeg");

        let summary = run(&src, &dest, |_| {}).unwrap();
        assert_eq!(summary.files, 1);
        assert_eq!(summary.covers, 0, "undecodable cover gets no eink");
        assert!(dest.join("cover.jpg").exists(), "but is still copied");
        assert!(!dest.join("cover.eink").exists());
        std::fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn plan_tracks_lays_out_artist_album_and_one_cover_per_album() {
        let tmp = std::env::temp_dir().join(format!("soul-import-plant-{}", std::process::id()));
        let album = tmp.join("src/whatever");
        write(&album.join("01.flac"), b"a");
        write(&album.join("02.flac"), b"b");
        write(
            &album.join("cover.png"),
            &crate::media::eink_export::tiny_cover_png(),
        );
        let dest = tmp.join("dest");
        let tracks = vec![
            TrackSource {
                src: album.join("01.flac"),
                artist: Some("The Band".to_owned()),
                album: Some("My Album".to_owned()),
            },
            TrackSource {
                src: album.join("02.flac"),
                artist: Some("The Band".to_owned()),
                album: Some("My Album".to_owned()),
            },
        ];
        let items = plan_tracks(&tracks, &dest);
        assert_eq!(
            items.iter().filter(|i| !i.is_cover).count(),
            2,
            "both tracks"
        );
        assert_eq!(
            items.iter().filter(|i| i.is_cover).count(),
            1,
            "one cover for the album, not one per track"
        );
        let t1 = items
            .iter()
            .find(|i| i.src.ends_with("01.flac"))
            .expect("track 1 planned");
        assert_eq!(t1.dest, dest.join("The Band/My Album/01.flac"));
        let cover = items.iter().find(|i| i.is_cover).expect("cover planned");
        assert_eq!(cover.dest, dest.join("The Band/My Album/cover.png"));
        std::fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn sanitize_replaces_forbidden_chars_and_falls_back() {
        assert_eq!(sanitize(Some("A/B: C?"), "x"), "A_B_ C_");
        assert_eq!(sanitize(None, "Unknown"), "Unknown");
        assert_eq!(sanitize(Some("   "), "Unknown"), "Unknown");
        assert_eq!(sanitize(Some("trailing dots.. "), "x"), "trailing dots");
    }

    #[test]
    fn device_rel_path_matches_the_import_layout() {
        let t = TrackSource {
            src: Path::new("/music/whatever/01 - song.flac").to_path_buf(),
            artist: Some("A/C: DC".to_owned()),
            album: Some("Back".to_owned()),
        };
        assert_eq!(device_rel_path(&t).unwrap(), "A_C_ DC/Back/01 - song.flac");
        // Missing tags fall back exactly like plan_tracks' folder layout.
        let u = TrackSource {
            src: Path::new("x.mp3").to_path_buf(),
            artist: None,
            album: None,
        };
        assert_eq!(
            device_rel_path(&u).unwrap(),
            "Unknown Artist/Unknown Album/x.mp3"
        );
    }

    #[test]
    fn playlist_m3u8_is_extended_and_root_relative() {
        let entries = vec![
            M3uEntry {
                rel_path: "A/Album/01.flac".to_owned(),
                duration_secs: 180,
                artist: "A".to_owned(),
                title: "One".to_owned(),
            },
            M3uEntry {
                rel_path: "B/\u{c1}lbum/02.flac".to_owned(), // non-ASCII survives (UTF-8)
                duration_secs: -1,
                artist: "B".to_owned(),
                title: "Two".to_owned(),
            },
        ];
        let s = playlist_m3u8(&entries);
        assert!(s.starts_with("#EXTM3U\n"), "has the EXTM3U header");
        assert!(s.contains("#EXTINF:180,A - One\nA/Album/01.flac\n"));
        assert!(s.contains("#EXTINF:-1,B - Two\nB/\u{c1}lbum/02.flac\n"));
    }

    #[test]
    fn write_playlists_keeps_only_on_device_tracks() {
        let tmp = std::env::temp_dir().join(format!("soul-import-pl-{}", std::process::id()));
        let drive = tmp.join("drive");
        write(&drive.join("A/Album/01.flac"), b"a");
        write(&drive.join("A/Album/02.flac"), b"b");
        let entry = |rel: &str, title: &str| M3uEntry {
            rel_path: rel.to_owned(),
            duration_secs: 100,
            artist: "A".to_owned(),
            title: title.to_owned(),
        };
        let playlists = vec![
            (
                "My Mix".to_owned(),
                vec![
                    entry("A/Album/01.flac", "One"),
                    entry("A/Album/missing.flac", "Gone"), // not on the device
                    entry("A/Album/02.flac", "Two"),
                ],
            ),
            ("Empty".to_owned(), vec![entry("Nope/x.flac", "X")]), // all missing
        ];

        let n = write_playlists(&drive, &playlists);
        assert_eq!(n, 1, "only the playlist with on-device tracks is written");
        let m3u = std::fs::read_to_string(drive.join("My Mix.m3u8")).unwrap();
        assert!(m3u.contains("A/Album/01.flac") && m3u.contains("A/Album/02.flac"));
        assert!(
            !m3u.contains("missing.flac"),
            "a track not on the device is dropped"
        );
        assert!(
            !drive.join("Empty.m3u8").exists(),
            "an all-missing playlist is not written"
        );
        std::fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn manifest_round_trips() {
        let tmp = std::env::temp_dir().join(format!("soul-import-mani-{}", std::process::id()));
        let drive = tmp.join("drive");
        std::fs::create_dir_all(&drive).unwrap();
        assert!(read_manifest(&drive).is_empty(), "no manifest yet is empty");
        let set: BTreeSet<String> = ["A/Album/01.flac", "A/Album/cover.eink"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        write_manifest(&drive, &set).unwrap();
        assert_eq!(read_manifest(&drive), set);
        std::fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn prune_extras_removes_only_deselected_manifest_files() {
        let tmp = std::env::temp_dir().join(format!("soul-import-prune-{}", std::process::id()));
        let drive = tmp.join("drive");
        write(&drive.join("A/Keep/01.flac"), b"keep");
        write(&drive.join("A/Drop/02.flac"), b"drop-me");
        write(&drive.join("A/Drop/cover.eink"), b"eink");
        write(&drive.join("user-notes.txt"), b"do not touch"); // not in the manifest

        let manifest: BTreeSet<String> = ["A/Keep/01.flac", "A/Drop/02.flac", "A/Drop/cover.eink"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        let keep: BTreeSet<String> = ["A/Keep/01.flac"].iter().map(|s| (*s).to_owned()).collect();

        let (files, bytes) = prune_extras(&drive, &manifest, &keep);
        assert_eq!(files, 2, "the two deselected manifest files are removed");
        assert_eq!(bytes, (b"drop-me".len() + b"eink".len()) as u64);
        assert!(drive.join("A/Keep/01.flac").exists(), "a kept file stays");
        assert!(!drive.join("A/Drop/02.flac").exists());
        assert!(
            !drive.join("A/Drop").exists(),
            "the now-empty album dir is pruned"
        );
        assert!(
            drive.join("user-notes.txt").exists(),
            "a file not in the manifest is never touched"
        );
        std::fs::remove_dir_all(&tmp).ok();
    }
}
