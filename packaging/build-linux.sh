#!/usr/bin/env bash
# Build every Linux package from one already-built release binary: .deb, .rpm
# and the staged tree the Flatpak is assembled from.
#
# One script rather than three CI steps because the formats are not independent,
# the RPM and the Flatpak both take their desktop entry and icon out of the
# .deb (see stage-linux.sh for why), so the order matters and getting it wrong
# produces packages that disagree about the app's identity.
#
# Usage: packaging/build-linux.sh [--skip-build]
#   Run from the repo root. Expects cargo-packager and cargo-generate-rpm.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
app="$root/app"
bin="$app/target/release/soul-audio-player"
version=$(grep -m1 '^version = ' "$app/Cargo.toml" | cut -d'"' -f2)

if [ "${1:-}" != "--skip-build" ]; then
  echo "==> building the release binary"
  ( cd "$app" && cargo build --release --locked )
fi
[ -f "$bin" ] || { echo "no release binary at $bin" >&2; exit 1; }

# Strip before packaging, not via `[profile.release]`, so this stays a LINUX
# packaging decision: macOS needs its symbols for the signed bundle's crash
# reports, and Windows keeps its own. A full strip (symbols as well as debug
# info) takes ~23% off the binary and ~30% off the .deb, worth it for
# something every user downloads, and backtraces are off by default anyway
# (`panic.backtrace=disabled`). It also clears lintian's
# `unstripped-binary-or-object`, which `--strip-debug` alone does not: that
# leaves `.symtab` behind and saves only 2%.
echo "==> stripping"
before=$(stat -c%s "$bin")
strip "$bin"
echo "    $(numfmt --to=iec "$before") -> $(numfmt --to=iec "$(stat -c%s "$bin")")"

# Debian wants a changelog at /usr/share/doc/<pkg>/changelog.gz; without one
# lintian errors. Generated rather than committed so it cannot go stale against
# the version actually being built, and `-n` keeps gzip from embedding a
# timestamp so the package stays reproducible.
# The .deb declares `libc6 (>= X)`. That number is a promise about which
# releases the binary loads on, and it is only true by inspection, so check it
# against the binary rather than trusting whoever edited Cargo.toml last.
#
# The floor is the highest NON-WEAK glibc version referenced: weak versioned
# symbols (Rust's std uses pidfd_spawnp/pidfd_getpid from 2.39) resolve to an
# older fallback when absent, so counting them would overstate the requirement
# and turn away users whose machines are fine.
echo "==> glibc floor"
need=$(objdump -T "$bin" | awk '$2!="w" && /GLIBC_/ {
         for (i=1;i<=NF;i++) if ($i ~ /^\(GLIBC_/) { gsub(/[()]|GLIBC_/,"",$i); print $i }
       }' | sort -uV | tail -1)
declared=$(grep -oE '"libc6 \(>= [0-9.]+\)"' "$app/Cargo.toml" | grep -oE '[0-9]+\.[0-9]+' | head -1)
echo "    binary needs glibc $need; .deb declares $declared"
[ "$need" = "$declared" ] || {
  echo "mismatch: the .deb promises libc6 >= $declared but the binary needs $need." >&2
  echo "Update [package.metadata.packager.deb] depends in app/Cargo.toml." >&2
  exit 1
}

echo "==> changelog"
mkdir -p "$root/packaging/deb/generated"
{
  echo "soul-audio-player ($version) stable; urgency=medium"
  echo
  echo "  * Soul Audio Player $version."
  echo "    Release notes: https://github.com/soulaudio/player/releases/tag/v$version"
  echo
  echo " -- datadir s. r. o. <hello@datadir.co>  $(date -R)"
} | gzip -9n > "$root/packaging/deb/generated/changelog.gz"

echo "==> .deb"
( cd "$app" && cargo packager --release -f deb )
deb=$(ls "$app"/target/release/*.deb | head -1)
echo "    $deb"

# NOTE: no `Provides`/`Conflicts`/`Replaces` here, and none are needed.
#
# The binary rename (soul-player-rune -> soul-audio-player) changes the .deb's
# FILENAME, which cargo-packager builds from the main binary's name, but NOT the
# package's identity: `Package:` is the kebab-cased `product-name` ("Soul
# Player" -> soul-audio-player), so it has read `soul-audio-player` since long before the
# rename, the published 0.4.2 package proves it, filename
# soul-player-rune_0.4.2_amd64.deb with `Package: soul-audio-player` inside.
#
# So an upgrade is an ordinary same-package upgrade in which one file moved,
# and dpkg removes paths the new version no longer ships: installing 0.4.2 then
# this build leaves exactly one binary and one desktop entry ("Unpacking
# soul-audio-player over (0.4.2)"), same as rpm. Adding transition fields would be
# declaring a rename that never happened.

echo "==> staging shared files (desktop entry + icon, from the .deb)"
stage="$app/target/release/linux-stage"
"$root/packaging/stage-linux.sh" "$deb" "$stage" >/dev/null
echo "    $stage"

echo "==> .rpm"
( cd "$app" && cargo generate-rpm )
rpm=$(ls "$app"/target/generate-rpm/*.rpm 2>/dev/null | head -1 || true)
echo "    ${rpm:-<none>}"

echo
echo "built:"
ls -la "$deb" ${rpm:+"$rpm"} 2>/dev/null
