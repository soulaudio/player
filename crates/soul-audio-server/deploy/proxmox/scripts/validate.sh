#!/usr/bin/env bash
# Validate a deployed soul-audio-server: health, readiness, admin login, index
# sync, and a Range-streamed track. Usage:
#   SOUL_ADMIN_PASSWORD=... ./validate.sh http://192.168.1.180:8080
set -euo pipefail
base="${1:?usage: validate.sh <base-url>}"
user="${SOUL_ADMIN_USER:-admin}"
pass="${SOUL_ADMIN_PASSWORD:?set SOUL_ADMIN_PASSWORD}"

echo "waiting for /healthz at $base ..."
for _ in $(seq 1 60); do
  if curl -fsS "$base/healthz" >/dev/null 2>&1; then break; fi
  sleep 2
done
curl -fsS "$base/healthz" >/dev/null || { echo "FAIL: no /healthz"; exit 1; }

echo "waiting for /readyz (scan) ..."
for _ in $(seq 1 300); do
  if [ "$(curl -s -o /dev/null -w '%{http_code}' "$base/readyz")" = 200 ]; then break; fi
  sleep 2
done
[ "$(curl -s -o /dev/null -w '%{http_code}' "$base/readyz")" = 200 ] || { echo "FAIL: not ready"; exit 1; }

# Capture each response before parsing (never pipe curl straight into jq: a
# slow writer racing jq's early close yields a spurious write error).
login=$(curl -fsS -X POST "$base/admin/api/login" -H 'content-type: application/json' \
         -d "{\"username\":\"$user\",\"password\":\"$pass\"}")
tok=$(jq -r .access_token <<<"$login")
[ -n "$tok" ] && [ "$tok" != null ] || { echo "FAIL: login"; exit 1; }
auth="authorization: Bearer $tok"

albums=$(curl -fsS "$base/admin/api/library/albums?limit=1" -H "$auth")
album=$(jq -r '.[0].album_key' <<<"$albums")
[ -n "$album" ] && [ "$album" != null ] || { echo "FAIL: no albums (is music mounted + scanned?)"; exit 1; }
detail=$(curl -fsS "$base/admin/api/library/albums/$album" -H "$auth")
track=$(jq -r '.tracks[0].id' <<<"$detail")
[ -n "$track" ] && [ "$track" != null ] || { echo "FAIL: album has no tracks"; exit 1; }

# `|| true`: the request itself is what we assert on (the status below). Some
# curl builds report a body write-error exit after a successful Range transfer;
# that must not bypass the status check, and a real failure still shows as a
# non-206 code.
code=$(curl -s -o /dev/null -w '%{http_code}' -r 0-4095 "$base/v0/track/$track" -H "$auth" || true)
[ "$code" = 206 ] || { echo "FAIL: range stream returned $code"; exit 1; }
echo "OK: healthz, readyz, login, album $album, streamed track $track ($code)"
