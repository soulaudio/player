#!/bin/sh
# Soul Audio Player installer for Linux and macOS.
#
#   curl -fsSL https://player.soulaudio.co/install.sh | sh
#
# Or, if you would rather read it first (and you should, for anything you pipe
# into a shell):
#
#   curl -fsSL https://player.soulaudio.co/install.sh -o install.sh
#   less install.sh && sh install.sh
#
# Options (after `sh -s --` when piping):
#
#   --version 0.4.7   install that release instead of the latest
#   --uninstall       remove Soul Audio Player (settings and library index are kept)
#   --uninstall --purge
#                     remove Soul Audio Player and everything it stored
#
# Running it again updates an existing install in place.
#
# What it does: resolves the latest release, picks the right package for this
# OS, architecture, and package manager, verifies it against the release's
# published SHA256SUMS, and installs it. It refuses to install anything whose
# checksum does not match, and it never installs a package this system cannot
# run (the glibc floor is checked up front).
#
# Windows is not covered here: download the .exe installer from the releases
# page.
#
# This file is the only copy. website/ copies it into its public/ at build time
# (the copy is gitignored), so what player.soulaudio.co serves is always this
# file and the two cannot drift.
set -eu

# Colour variables, empty until detect_term (below) resolves them.
ACCENT='' BOLD='' GREEN='' RED='' RESET=''

REPO="${SOUL_AUDIO_PLAYER_REPO:-soulaudio/player}"
# SOUL_AUDIO_PLAYER_RELEASES_URL points the script at a mirror laid out like a GitHub
# releases page (latest/download/..., download/<tag>/...). The release workflow
# uses it to run this exact script against a release before it is published.
BASE="${SOUL_AUDIO_PLAYER_RELEASES_URL:-https://github.com/${REPO}/releases}"
# The lowest glibc the release binaries are built against; see docs/INSTALL.md.
MIN_GLIBC_MAJOR=2
MIN_GLIBC_MINOR=35

say() { printf '%s\n' "$*"; }
err() { printf '%sinstall:%s %s\n' "$RED" "$RESET" "$*" >&2; exit 1; }

# Probe the terminal once: width (for the banner), colour, and charset. Sets
# TERM_COLS, HAVE_WIDTH, USE_UTF8, COLOR_ON, ACCENT, BOLD, RESET. Run before
# argument parsing so the banner and any error line share one resolution.
detect_term() {
	# Width. COLUMNS wins (lets the user and the tests set it). Otherwise, only
	# if stdout is a terminal, ask the controlling terminal: under `curl | sh`
	# stdin is the script, so the size has to come from /dev/tty, not tput's own
	# streams. If neither, there is no terminal to draw on.
	TERM_COLS=80
	HAVE_WIDTH=0
	case "${COLUMNS:-}" in
		'') ;;
		*[!0-9]*) ;;
		*) TERM_COLS=$COLUMNS; HAVE_WIDTH=1 ;;
	esac
	if [ "$HAVE_WIDTH" = 0 ] && [ -t 1 ]; then
		HAVE_WIDTH=1
		_sz=$(stty size </dev/tty 2>/dev/null || true)
		_c=${_sz#* }
		case "$_c" in '' | *[!0-9]*) _c=$(tput cols </dev/tty 2>/dev/null || echo 80) ;; esac
		case "$_c" in '' | *[!0-9]*) _c=80 ;; esac
		TERM_COLS=$_c
	fi

	# Charset. locale(1) already resolves LC_ALL > LC_CTYPE > LANG; trust it.
	USE_UTF8=0
	_cm=$(locale charmap 2>/dev/null || true)
	if [ -n "$_cm" ]; then
		case "$_cm" in *UTF-8* | *utf8* | *UTF8*) USE_UTF8=1 ;; esac
	else
		_loc=${LC_ALL:-${LC_CTYPE:-${LANG:-}}}
		case "$_loc" in *UTF-8* | *utf8* | *UTF8*) USE_UTF8=1 ;; esac
	fi

	# Colour: NO_COLOR off, then CLICOLOR_FORCE on, then a real terminal.
	COLOR_ON=0
	if [ -n "${NO_COLOR:-}" ]; then
		COLOR_ON=0
	elif [ -n "${CLICOLOR_FORCE:-}" ] && [ "${CLICOLOR_FORCE:-}" != 0 ]; then
		COLOR_ON=1
	elif [ -t 1 ] && [ "${TERM:-}" != dumb ]; then
		COLOR_ON=1
	fi

	if [ "$COLOR_ON" = 1 ]; then
		RESET=$(tput sgr0 2>/dev/null || printf '\033[0m')
		BOLD=$(tput bold 2>/dev/null || printf '\033[1m')
		GREEN=$(tput setaf 2 2>/dev/null || printf '\033[32m')
		RED=$(tput setaf 1 2>/dev/null || printf '\033[31m')
		# The brand purple is not a standard ANSI colour, so pick by capability.
		case "${COLORTERM:-}" in
			truecolor | 24bit) ACCENT=$(printf '\033[38;2;104;69;201m') ;;
			*)
				_nc=$(tput colors 2>/dev/null || echo 0)
				case "$_nc" in *[!0-9]*) _nc=0 ;; esac
				if [ "$_nc" -ge 256 ]; then
					ACCENT=$(tput setaf 97 2>/dev/null || printf '\033[38;5;97m')
				else
					ACCENT=$(tput setaf 5 2>/dev/null || printf '\033[35m')
				fi
				;;
		esac
	fi
}
detect_term

want_version=
action=install
purge=
while [ $# -gt 0 ]; do
	case "$1" in
		--version)
			[ $# -ge 2 ] || err "--version needs a version, e.g. --version 0.4.7"
			want_version=${2#v}
			shift 2
			;;
		--version=*) want_version=${1#--version=}; want_version=${want_version#v}; shift ;;
		--uninstall) action=uninstall; shift ;;
		--purge) purge=1; shift ;;
		-h | --help)
			sed -n '2,/^set -eu/p' "$0" 2>/dev/null | sed -e '$d' -e 's/^# \{0,1\}//' ||
				say "see https://player.soulaudio.co/install.sh"
			exit 0
			;;
		*) err "unknown option: $1 (try --help)" ;;
	esac
done
[ -z "$purge" ] || [ "$action" = uninstall ] || err "--purge only goes with --uninstall"
case "$want_version" in
	"" | [0-9]*.[0-9]*.[0-9]*) ;;
	*) err "not a version: $want_version (expected something like 0.4.7)" ;;
esac

# ------------------------------------------------------------------- banner ---
# The Soul Audio mark, as ASCII, sized to the terminal. Baked in as text (no
# image, no tput-art dependency); regenerated by packaging/gen-ascii-mark.py
# from the brand mark (soul-mark-light.png). 12-row mark is 25 columns wide,
# 9-row mark is 19. Two charset variants: block for UTF-8, '#' otherwise.
art_wide_utf8() { cat <<'ART'
        ████████████   ██
       ████████████      
       ███████           
      █████            █ 
     ████           ████ 
     ███   █  █    ████  
    ███   ██ █    ████   
   ████   █ ██   █████   
  ████   █ ███   ████    
  ██    █████   ████     
 ██  ██████    ████      
    █████    ██████      
ART
}
art_wide_ascii() { cat <<'ART'
        ############   ##
       ############      
       #######           
      #####            # 
     ####           #### 
     ###   #  #    ####  
    ###   ## #    ####   
   ####   # ##   #####   
  ####   # ###   ####    
  ##    #####   ####     
 ##  ######    ####      
    #####    ######      
ART
}
art_med_utf8() { cat <<'ART'
      █████████   █
     ████████      
     ████          
    ███        ███ 
   ███  █ █   ████ 
  ███   ███  ████  
  ██   ████  ███   
 ██  █████  ███    
   █████   ████    
ART
}
art_med_ascii() { cat <<'ART'
      #########   #
     ########      
     ####          
    ###        ### 
   ###  # #   #### 
  ###   ###  ####  
  ##   ####  ###   
 ##  #####  ###    
   #####   ####    
ART
}

MARK9_W=19
WIDE_WORDMARK_ROW=6
WORDMARK="Soul Audio Player"
WORDMARK_LEN=17

# Strip trailing spaces (the art is padded; non-wordmark rows print clean).
rstrip() {
	s=$1
	while [ "${s%" "}" != "$s" ]; do s=${s%" "}; done
	printf '%s' "$s"
}

render_wide() {
	if [ "$USE_UTF8" = 1 ]; then _emit=art_wide_utf8; else _emit=art_wide_ascii; fi
	_n=0
	"$_emit" | while IFS= read -r _line; do
		_n=$((_n + 1))
		if [ "$_n" = "$WIDE_WORDMARK_ROW" ]; then
			printf '%s%s%s    %s%s%s\n' "$ACCENT" "$_line" "$RESET" "$BOLD" "$WORDMARK" "$RESET"
		else
			printf '%s%s%s\n' "$ACCENT" "$(rstrip "$_line")" "$RESET"
		fi
	done
}

render_medium() {
	if [ "$USE_UTF8" = 1 ]; then _emit=art_med_utf8; else _emit=art_med_ascii; fi
	_pad=$(((TERM_COLS - MARK9_W) / 2))
	[ "$_pad" -ge 0 ] || _pad=0
	_sp=$(printf '%*s' "$_pad" '')
	"$_emit" | while IFS= read -r _line; do
		printf '%s%s%s%s\n' "$_sp" "$ACCENT" "$(rstrip "$_line")" "$RESET"
	done
	_wpad=$(((TERM_COLS - WORDMARK_LEN) / 2))
	[ "$_wpad" -ge 0 ] || _wpad=0
	printf '%s%s%s%s\n' "$(printf '%*s' "$_wpad" '')" "$BOLD" "$WORDMARK" "$RESET"
}

banner() {
	if [ "$HAVE_WIDTH" = 0 ] || [ "$TERM_COLS" -lt 32 ]; then
		printf '%s%s%s\n\n' "$BOLD" "$WORDMARK" "$RESET"
		return 0
	fi
	if [ "$TERM_COLS" -lt 56 ]; then render_medium; else render_wide; fi
	printf '\n'
}

if [ "$action" = install ]; then banner; fi
if [ -n "${SOUL_AUDIO_PLAYER_BANNER_ONLY:-}" ]; then exit 0; fi

need() {
	command -v "$1" >/dev/null 2>&1 || err "this script needs $1, which is not installed"
}

# Retry transient failures (one asset of 0.4.6 returned 500 for a while).
# --retry-all-errors is curl 7.71+; older curls (RHEL/Alma 8 ship 7.61) reject
# the whole command over an unknown option, so only pass it when it exists.
curl_retry="--retry 3 --retry-delay 2"
if command -v curl >/dev/null 2>&1 && curl --help all 2>/dev/null | grep -q -- '--retry-all-errors'; then
	curl_retry="$curl_retry --retry-all-errors"
fi

# curl and wget are both common enough that requiring one specifically is rude.
fetch() {
	if command -v curl >/dev/null 2>&1; then
		curl -fsSL $curl_retry "$1" -o "$2"
	elif command -v wget >/dev/null 2>&1; then
		wget -qO "$2" --tries=4 "$1"
	else
		err "this script needs curl or wget"
	fi
}

fetch_stdout() {
	if command -v curl >/dev/null 2>&1; then
		curl -fsSL $curl_retry "$1"
	elif command -v wget >/dev/null 2>&1; then
		wget -qO- --tries=4 "$1"
	else
		err "this script needs curl or wget"
	fi
}

# ---------------------------------------------------------------- platform ---

os=$(uname -s)
arch=$(uname -m)

case "$arch" in
	x86_64 | amd64) arch=x86_64 ;;
	aarch64 | arm64) arch=aarch64 ;;
	*) err "unsupported architecture: $arch (x86_64 and aarch64 are built)" ;;
esac

case "$os" in
	Linux | Darwin) ;;
	MINGW* | MSYS* | CYGWIN*)
		err "Windows is not supported by this script. Download the .exe installer from ${BASE}/latest"
		;;
	*) err "unsupported OS: $os" ;;
esac

# Only elevate when the target actually needs root.
sudo_if_needed() {
	if [ "$(id -u)" -eq 0 ]; then
		"$@"
	else
		need sudo
		sudo "$@"
	fi
}

MAC_APP="/Applications/Soul Audio Player.app"
APPIMAGE_BIN="${HOME}/.local/bin/soul-audio-player"
DESKTOP_FILE="${HOME}/.local/share/applications/co.soulaudio.player.desktop"

# ---------------------------------------------------------------- uninstall ---

uninstall() {
	found=
	# --purge: the app knows where it keeps its settings, library index, caches
	# and logs on each OS, so it does that part first (only ever its own paths),
	# while the binary is still there. The same folders are then removed here
	# too, for when the app cannot run (an AppImage on a system without the
	# desktop libraries it links) or is already gone.
	if [ -n "$purge" ]; then
		if [ "$os" = Darwin ]; then
			exe="${MAC_APP}/Contents/MacOS/soul-audio-player"
		elif [ -x "$APPIMAGE_BIN" ]; then
			exe=$APPIMAGE_BIN
		else
			exe=$(command -v soul-audio-player 2>/dev/null || true)
		fi
		say "Removing Soul Audio Player's settings and data..."
		if [ -n "$exe" ] && [ -x "$exe" ]; then
			# Extract-and-run: an AppImage then needs no FUSE.
			APPIMAGE_EXTRACT_AND_RUN=1 "$exe" --uninstall >/dev/null 2>&1 ||
				say "(the app could not run to do it; removing its folders directly)"
		fi
		# Kept in step with data_paths() in app/src/uninstall.rs.
		if [ "$os" = Darwin ]; then
			lib="${HOME}/Library"
			id=co.soulaudio.player
			set -- "${lib}/Application Support/soul-audio-player" "${lib}/Caches/soul-audio-player" \
				"${lib}/Logs/Soul Audio Player" "${lib}/Saved Application State/${id}.savedState" \
				"${lib}/Preferences/${id}.plist" "${lib}/Caches/${id}" "${lib}/HTTPStorages/${id}"
		else
			set -- "${XDG_CONFIG_HOME:-${HOME}/.config}/soul-audio-player" \
				"${XDG_CACHE_HOME:-${HOME}/.cache}/soul-audio-player" \
				"${XDG_DATA_HOME:-${HOME}/.local/share}/soul-audio-player" \
				"${XDG_STATE_HOME:-${HOME}/.local/state}/soul-audio-player"
		fi
		for d in "$@"; do
			if [ -e "$d" ]; then rm -rf "$d" && say "removed ${d}"; fi
		done
	fi
	if [ "$os" = Darwin ]; then
		if [ -d "$MAC_APP" ]; then
			found=1
			if [ -w /Applications ]; then rm -rf "$MAC_APP"; else sudo_if_needed rm -rf "$MAC_APP"; fi
			say "Removed ${MAC_APP}."
		fi
	else
		if command -v dpkg >/dev/null 2>&1 && dpkg -s soul-audio-player >/dev/null 2>&1; then
			found=1
			say "Removing the package with apt..."
			sudo_if_needed apt-get remove -y soul-audio-player
		elif command -v rpm >/dev/null 2>&1 && rpm -q soul-audio-player >/dev/null 2>&1; then
			found=1
			if command -v dnf >/dev/null 2>&1; then
				say "Removing the package with dnf..."
				sudo_if_needed dnf remove -y soul-audio-player
			else
				say "Removing the package with zypper..."
				sudo_if_needed zypper --non-interactive remove soul-audio-player
			fi
		fi
		if [ -e "$APPIMAGE_BIN" ] || [ -e "$DESKTOP_FILE" ]; then
			found=1
			rm -f "$APPIMAGE_BIN" "$DESKTOP_FILE"
			say "Removed ${APPIMAGE_BIN}."
		fi
	fi
	if [ -z "$found" ] && [ -z "$purge" ]; then
		say "Soul Audio Player is not installed (nothing installed by this script was found)."
	elif [ -z "$purge" ]; then
		say "Done. Settings and the library index were kept; remove them too with --uninstall --purge."
	else
		say "Done. Soul Audio Player and everything it stored are gone."
	fi
}

if [ "$action" = uninstall ]; then
	uninstall
	exit 0
fi

# The packages declare glibc 2.35, so apt/dnf would refuse anyway, but an
# AppImage would install happily and then fail to start. Say so up front.
check_glibc() {
	[ "$os" = Linux ] || return 0
	command -v ldd >/dev/null 2>&1 || return 0
	v=$(ldd --version 2>/dev/null | head -n1 | tr ' ' '\n' | grep -E '^[0-9]+\.[0-9]+$' | tail -n1) || return 0
	[ -n "$v" ] || return 0
	major=${v%%.*}
	minor=${v##*.}
	if [ "$major" -lt "$MIN_GLIBC_MAJOR" ] ||
		{ [ "$major" -eq "$MIN_GLIBC_MAJOR" ] && [ "$minor" -lt "$MIN_GLIBC_MINOR" ]; }; then
		err "glibc ${v} is below the ${MIN_GLIBC_MAJOR}.${MIN_GLIBC_MINOR} floor this build needs"
	fi
}
check_glibc

# ----------------------------------------------------------------- version ---

# latest.json lives at a stable URL (the in-app updater reads the same file), so
# resolving the version needs no API token and no rate limit.
if [ -n "$want_version" ]; then
	version=$want_version
	tag="v${version}"
	say "Installing ${tag} (asked for)."
else
	say "Resolving the latest release..."
	manifest=$(fetch_stdout "${BASE}/latest/download/latest.json") ||
		err "could not reach ${BASE}/latest/download/latest.json"
	version=$(printf '%s' "$manifest" | tr ',' '\n' | sed -n 's/.*"version"[[:space:]]*:[[:space:]]*"v\{0,1\}\([^"]*\)".*/\1/p' | head -n1)
	[ -n "$version" ] || err "could not read a version out of latest.json"
	tag="v${version}"
	say "Latest release is ${tag}."
fi

# ----------------------------------------------------------------- package ---

# Pick the package this system can actually install, preferring one its package
# manager owns (so updates arrive through apt/dnf) over a loose AppImage.
kind=
asset=
if [ "$os" = Darwin ]; then
	kind=dmg
	asset="Soul-Audio-Player_${version}_universal.dmg"
elif command -v dpkg >/dev/null 2>&1 && command -v apt-get >/dev/null 2>&1; then
	kind=deb
	case "$arch" in
		x86_64) asset="soul-audio-player_${version}_amd64.deb" ;;
		aarch64) asset="soul-audio-player_${version}_arm64.deb" ;;
	esac
elif command -v rpm >/dev/null 2>&1 && { command -v dnf >/dev/null 2>&1 || command -v zypper >/dev/null 2>&1; }; then
	# openSUSE ships rpm with zypper and no dnf. Without this it fell through
	# to the AppImage, quietly contradicting the docs that promise an rpm.
	kind=rpm
	asset="soul-audio-player-${version}-1.${arch}.rpm"
else
	kind=appimage
	asset="soul-audio-player_${version}_${arch}.AppImage"
fi

url="${BASE}/download/${tag}/${asset}"

# --------------------------------------------------------------- download ---

tmp=$(mktemp -d)
cleanup() { rm -rf "$tmp"; }
trap cleanup EXIT INT TERM

say "Downloading ${asset}..."
fetch "$url" "${tmp}/${asset}" || err "download failed: ${url} (is ${tag} a published release?)"

say "Verifying checksum..."
fetch "${BASE}/download/${tag}/SHA256SUMS" "${tmp}/SHA256SUMS" ||
	err "could not fetch SHA256SUMS, refusing to install unverified"

# Parsed in the shell rather than with awk: a minimal openSUSE image has no
# awk, and the failure looked like "not listed in SHA256SUMS", which reads as
# a tampered download rather than a missing tool.
expected=
while read -r sum name; do
	name=${name#\*} # some sha256sum output marks binary mode with a leading *
	if [ "$name" = "$asset" ]; then
		expected=$sum
		break
	fi
done <"${tmp}/SHA256SUMS"
[ -n "$expected" ] || err "${asset} is not listed in SHA256SUMS"

if command -v sha256sum >/dev/null 2>&1; then
	actual=$(sha256sum "${tmp}/${asset}" | cut -d' ' -f1)
elif command -v shasum >/dev/null 2>&1; then
	actual=$(shasum -a 256 "${tmp}/${asset}" | cut -d' ' -f1)
else
	err "this script needs sha256sum or shasum to verify the download"
fi

[ "$actual" = "$expected" ] ||
	err "checksum mismatch for ${asset}: expected ${expected}, got ${actual}. NOT installing."
printf '%s%s%s\n' "$GREEN" "Checksum OK." "$RESET"

# ---------------------------------------------------------------- install ---

case "$kind" in
	deb)
		say "Installing with apt..."
		sudo_if_needed apt-get install -y --allow-downgrades "${tmp}/${asset}"
		say "Done. Updates will arrive through apt."
		;;
	rpm)
		if command -v dnf >/dev/null 2>&1; then
			say "Installing with dnf..."
			sudo_if_needed dnf install -y "${tmp}/${asset}"
			# `install` of an older rpm than the one installed does nothing;
			# going back to a pinned version is an explicit downgrade.
			if [ "$(rpm -q --qf '%{VERSION}' soul-audio-player 2>/dev/null)" != "$version" ]; then
				sudo_if_needed dnf downgrade -y "${tmp}/${asset}"
			fi
			say "Done. Updates will arrive through dnf."
		else
			say "Installing with zypper..."
			sudo_if_needed zypper --non-interactive install --allow-unsigned-rpm --oldpackage "${tmp}/${asset}"
			say "Done. Updates will arrive through zypper."
		fi
		;;
	*) ;;
esac

# What the package manager says is installed must be what was asked for: a
# package manager that quietly keeps another version is not an install.
installed=
case "$kind" in
	deb) installed=$(dpkg-query -W -f='${Version}' soul-audio-player 2>/dev/null || true) ;;
	rpm) installed=$(rpm -q --qf '%{VERSION}' soul-audio-player 2>/dev/null || true) ;;
esac
case "$kind" in
	deb | rpm) [ "$installed" = "$version" ] || err "the package manager reports soul-audio-player '${installed}', expected ${version}" ;;
esac

case "$kind" in
	appimage)
		bindir="${HOME}/.local/bin"
		appdir="${HOME}/.local/share/applications"
		mkdir -p "$bindir" "$appdir"
		# Into place with a rename, so a running copy is never half-overwritten
		# and an update that fails leaves the old one working.
		install -m 0755 "${tmp}/${asset}" "${bindir}/.soul-audio-player.new"
		mv -f "${bindir}/.soul-audio-player.new" "${bindir}/soul-audio-player"
		cat >"${appdir}/co.soulaudio.player.desktop" <<-DESKTOP
			[Desktop Entry]
			Type=Application
			Name=Soul Audio Player
			Comment=Play your music library, gapless and bit-perfect
			Exec=${bindir}/soul-audio-player %U
			Icon=co.soulaudio.player
			Categories=AudioVideo;Audio;Player;
			Terminal=false
		DESKTOP
		say "Installed to ${bindir}/soul-audio-player."
		case ":${PATH}:" in
			*":${bindir}:"*) ;;
			*) say "Note: ${bindir} is not on your PATH." ;;
		esac
		say "The AppImage updates itself from inside the app."
		;;
	dmg)
		say "Mounting the disk image..."
		mountpoint=$(hdiutil attach -nobrowse -readonly "${tmp}/${asset}" |
			grep -o '/Volumes/.*' | head -n1)
		[ -n "$mountpoint" ] || err "could not mount ${asset}"
		# Detach even if the copy fails, so a failed run does not leave the
		# image mounted.
		trap 'hdiutil detach "$mountpoint" >/dev/null 2>&1 || true; cleanup' EXIT INT TERM
		[ -d "${mountpoint}/Soul Audio Player.app" ] || err "${asset} does not contain Soul Audio Player.app"
		# /Applications is writable for admin accounts; a standard account
		# needs sudo for it.
		as=
		[ -w /Applications ] || { need sudo; as=sudo; say "/Applications needs administrator rights; sudo may ask for your password."; }
		staged="/Applications/.Soul Audio Player.app.installing"
		$as rm -rf "$staged"
		say "Copying Soul Audio Player.app to /Applications..."
		# ditto keeps the bundle's symlinks, permissions and extended attributes
		# exactly as built; cp -R does not always.
		$as ditto "${mountpoint}/Soul Audio Player.app" "$staged" || { $as rm -rf "$staged"; err "copy failed; the existing app was left alone"; }
		got=$(defaults read "${staged}/Contents/Info" CFBundleShortVersionString 2>/dev/null || true)
		[ "$got" = "$version" ] || { $as rm -rf "$staged"; err "the copied app reports version '${got}', expected ${version}; NOT installed"; }
		# The old app is only removed once the new one is complete next to it.
		if pgrep -x soul-audio-player >/dev/null 2>&1; then
			say "Soul Audio Player is running; quit and reopen it to use ${version}."
		fi
		$as rm -rf "$MAC_APP"
		$as mv "$staged" "$MAC_APP"
		say "Done. Open Soul Audio Player from Applications. Later updates install from inside the app."
		;;
esac
