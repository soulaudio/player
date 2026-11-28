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
exe="$root/app/target/debug/soul-player"
[ -f "$exe.exe" ] && exe="$exe.exe"

# The app expects a native path; convert from the MSYS path on Windows.
data="$root/testdata"
data_native="$(cygpath -w "$data" 2>/dev/null || echo "$data")"
# A small isolated album (one track + side-image scans) for the Scans gallery
# snapshot, kept out of the shared flat testdata so it never perturbs the many
# `testdata_dir()` count-based tests.
scans_data="$root/app/testdata/lib"
scans_data_native="$(cygpath -w "$scans_data" 2>/dev/null || echo "$scans_data")"

snap() { # snap <name> <scene|-> <theme> [folder_native] [size] [extra flags...]
  local name="$1" scene="$2" theme="$3"
  local folder="${4:-$data_native}" size="${5:-1100x720}"
  local extra=()
  [ "$#" -gt 5 ] && extra=("${@:6}")
  local args=(--snap "$out/$name.png" --size "$size" --scale 2 --theme "$theme" "${extra[@]}")
  [ "$scene" != "-" ] && args+=(--scene "$scene")
  SOUL_PLAYER_FOLDER="$folder" SOUL_PLAYER_NO_UPDATE=1 "$exe" "${args[@]}" >/dev/null 2>&1
  echo "  $out/$name.png"
}

echo "Rendering UI snapshots to $out:"
snap library-dark  -           dark
snap library-light -           light
snap settings      settings    dark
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
echo "Done. Open the PNGs to inspect the rendered UI."
