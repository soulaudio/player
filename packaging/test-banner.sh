#!/bin/sh
# Network-free test of the installer's banner (packaging/install.sh), driven
# through the SOUL_PLAYER_BANNER_ONLY seam: it runs the capability probe and the
# banner, then exits before any download. Width, colour and charset are all
# environment-overridable, so almost every branch is testable without a pty.
set -eu

HERE=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
INSTALL="${HERE}/install.sh"
fails=0

run() { env "$@" SOUL_PLAYER_BANNER_ONLY=1 sh "$INSTALL"; }
ok() { printf 'ok: %s\n' "$1"; }
no() { printf 'FAIL: %s\n' "$1" >&2; fails=$((fails + 1)); }

# Assert that some / no output line matches an extended regex.
hasline() { if printf '%s\n' "$3" | grep -Eq -- "$2"; then ok "$1"; else no "$1 (no line ~ /$2/)"; fi; }
noline() { if printf '%s\n' "$3" | grep -Eq -- "$2"; then no "$1 (unexpected ~ /$2/)"; else ok "$1"; fi; }

# --- tiers (piped, so colour is off and the text is plain) ---
out=$(run COLUMNS=80 LC_ALL=C)
hasline "wide: mark drawn" '############   ##' "$out"
hasline "wide: wordmark beside the mark" '#.*Soul Audio Player' "$out"

out=$(run COLUMNS=40 LC_ALL=C)
hasline "medium: mark drawn" '#########   #' "$out"
hasline "medium: wordmark present" 'Soul Audio Player' "$out"
noline "medium: wordmark on its own line" '#.*Soul Audio Player' "$out"
noline "medium: not the wide top row" '############   ##' "$out"

out=$(run COLUMNS=20 LC_ALL=C)
hasline "plain: wordmark only" 'Soul Audio Player' "$out"
noline "plain: no art" '#####' "$out"

out=$(run LC_ALL=C) # piped, no COLUMNS: no terminal to measure
hasline "no-tty: plain wordmark" 'Soul Audio Player' "$out"
noline "no-tty: no art" '#####' "$out"

# --- charset ---
out=$(run COLUMNS=80 LC_ALL=C.UTF-8)
hasline "utf8: block mark" '█' "$out"
out=$(run COLUMNS=80 LC_ALL=C)
noline "ascii: no block mark" '█' "$out"
hasline "ascii: hash mark" '#####' "$out"

# --- colour on the installer's own lines (forced, so no pty is needed) ---
esc=$(printf '\033')
out=$(env CLICOLOR_FORCE=1 SOUL_PLAYER_BANNER_ONLY=1 sh "$INSTALL" --bogus 2>&1 || true)
hasline "err: coloured when colour is forced" "$esc" "$out"
out=$(env NO_COLOR=1 CLICOLOR_FORCE=1 SOUL_PLAYER_BANNER_ONLY=1 sh "$INSTALL" --bogus 2>&1 || true)
noline "err: NO_COLOR wins, stays plain" "$esc" "$out"

# --- golden snapshots (colour off; catches any change to the baked art) ---
snap() { # label, COLUMNS, LC_ALL, golden file
	_got=$(run COLUMNS="$2" LC_ALL="$3")
	_want=$(cat "${HERE}/testdata/banner/$4")
	if [ "$_got" = "$_want" ]; then ok "snapshot $1"; else no "snapshot $1 drifted"; fi
}
snap "wide utf8" 80 C.UTF-8 wide-utf8.txt
snap "wide ascii" 80 C wide-ascii.txt
snap "medium" 40 C medium-ascii.txt
snap "plain" 20 C plain.txt

printf '\n%s\n' "banner tests: $fails failed"
[ "$fails" -eq 0 ]
