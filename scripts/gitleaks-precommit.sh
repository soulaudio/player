#!/bin/sh
# Pre-commit secret scan: run gitleaks over the STAGED changes so a credential
# is caught before it is committed, not after it has already landed in history.
#
# This is a best-effort local convenience. The authoritative gate is the
# "CI - Security / gitleaks" job, which scans every push regardless of whether
# a contributor installed the hook. So if gitleaks is not on PATH we print how
# to get it and let the commit through rather than blocking people who have not
# set it up; CI still has their back.
set -eu

if ! command -v gitleaks >/dev/null 2>&1; then
  echo "note: gitleaks not installed; skipping the local staged-secret scan."
  echo "      CI still scans every push (CI - Security / gitleaks)."
  echo "      install to catch secrets pre-commit: https://github.com/gitleaks/gitleaks"
  exit 0
fi

# `protect --staged` scans only what is about to be committed (fast), and is the
# command gitleaks ships in its own pre-commit integration. A finding exits
# non-zero and blocks the commit; --redact keeps the secret out of the output.
exec gitleaks protect --staged --redact --no-banner
