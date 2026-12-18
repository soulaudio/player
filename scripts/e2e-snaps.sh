#!/usr/bin/env bash
# Visual e2e: render the real Rune UI head to PNGs for inspection.
#
# Rune's headless `--snap` renders the actual app offscreen (GPU, no visible
# window), so this works both on a dev box and in CI (software Vulkan + Xvfb),
# and sidesteps the "GUI window is invisible to the agent" problem entirely. It
# drives the committed `--scene`s (see app/src/main.rs) to capture each view.
#
# Inspect the PNGs by eye. A future step can diff them against committed
# references for visual-regression e2e in CI.
#
# Usage:  scripts/e2e-snaps.sh [OUT_DIR]      (default: app/target/e2e-snaps)
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
out="${1:-$root/app/target/e2e-snaps}"
mkdir -p "$out"

# The Rune head is a nested nightly workspace; its toolchain resolves from CWD.
( cd "$root/app" && cargo build )
exe="$root/app/target/debug/soul-audio-player"
[ -f "$exe.exe" ] && exe="$exe.exe"

# The app expects a native path; convert from the MSYS path on Windows.
data="$root/testdata"
data_native="$(cygpath -w "$data" 2>/dev/null || echo "$data")"
# A small isolated album (one track + side-image scans) for the Scans gallery
# snapshot, kept out of the shared flat testdata so it never perturbs the many
# `testdata_dir()` count-based tests.
scans_data="$root/app/testdata/lib"
scans_data_native="$(cygpath -w "$scans_data" 2>/dev/null || echo "$scans_data")"
# A single-file cue image (Album.wav + a sidecar Album.cue naming 3 AUDIO tracks):
# the scan SPLITS it into virtual tracks, so the default Tracks view lists the three
# (Alpha / Bravo / Charlie). Proves the cue split shows in the UI.
cue_split="$root/app/testdata/cue-split/Album"
cue_split_native="$(cygpath -w "$cue_split" 2>/dev/null || echo "$cue_split")"

snap() { # snap <name> <scene|-> <theme> [folder_native] [size] [extra flags...]
  local name="$1" scene="$2" theme="$3"
  local folder="${4:-$data_native}" size="${5:-1100x720}"
  local extra=()
  [ "$#" -gt 5 ] && extra=("${@:6}")
  local args=(--snap "$out/$name.png" --size "$size" --scale 2 --theme "$theme" "${extra[@]}")
  [ "$scene" != "-" ] && args+=(--scene "$scene")
  SOUL_AUDIO_PLAYER_FOLDER="$folder" SOUL_AUDIO_PLAYER_NO_UPDATE=1 "$exe" "${args[@]}" >/dev/null 2>&1
  echo "  $out/$name.png"
}

echo "Rendering UI snapshots to $out:"
snap library-dark  -           dark
snap library-light -           light
snap settings      settings    dark
# The EQ response graph with a live spectrum whose high end is silent (at the display
# floor). Guards the "weird triangle fanning to the corner" bug: Catmull-Rom smoothing
# used to overshoot the sharp drop-to-floor below the fill baseline, self-intersecting
# the fill polygon. The spectrum should drop cleanly with a flat floor, no triangle.
snap settings-audio-eq-silent-high settings-audio-eq-silent-high dark "$data_native" 1200x1340
snap search        search      dark
snap no-match      no-match    dark
# `--frames 2` renders two frames before the snap so the cached thumbnails upload and
# the measured content-pane width settles (one frame leaves muted placeholders). The
# NARROW snap is a desktop-but-narrow 800px (above the 640 mobile breakpoint), so the
# grid's own flex-wrap reflow to fewer columns is visible -- not the mobile nav menu.
snap album-scans        album-scans dark "$scans_data_native" 1100x720 --frames 2
snap album-scans-narrow album-scans dark "$scans_data_native" 800x720  --frames 2
# A WIDE window: the grid's flex-wrap reflows to more columns than the 1100 default.
# Pair with `album-scans-narrow` to see responsiveness at both ends on the demo album.
snap album-scans-wide   album-scans dark "$scans_data_native" 1600x1000 --frames 2
# The fullscreen viewer open on the first scan, fit to the viewport over the dimmed backdrop.
snap album-scans-viewer album-scans-viewer dark "$scans_data_native" 1100x720 --frames 2
# The same viewer stepped one page on (Right / Next): the second scan, caption "2 / N", Prev lit.
snap album-scans-viewer-next album-scans-viewer-next dark "$scans_data_native" 1100x720 --frames 2
# A cue image scanned into virtual tracks: the default Tracks view lists the split
# (3 tracks Alpha / Bravo / Charlie, each the cue's own INDEX-bounded region).
snap cue-split - dark "$cue_split_native" 1100x760 --frames 4
# The cue album's detail page: proves the disc TITLE/PERFORMER name the album
# ("Cue Split Demo" / "Test Artist", not "Unknown") and that the sibling front.png
# resolves as the hero cover (the scene prewarms it so the snap sees real pixels).
snap cue-album-detail album-detail dark "$cue_split_native" 1100x760 --frames 6
echo "Done. Open the PNGs to inspect the rendered UI."
