#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Verify scripts/build-deb.sh produces a valid sigmaos-dpkg-genbuildinfo .deb.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

DEB="$("${ROOT}/scripts/build-deb.sh" --debug --output="$WORK" | tail -1)"
[ -f "$DEB" ] || { echo "FAIL: missing $DEB" >&2; exit 1; }

check_field() {
    local want="$1" got
    got="$(dpkg-deb --field "$DEB" "$2")"
    [ "$got" = "$want" ] || { echo "FAIL: $2: want '$want' got '$got'" >&2; exit 1; }
}

check_field "sigmaos-dpkg-genbuildinfo" Package
check_field "0.1.0-1" Version
case "$(dpkg-deb --field "$DEB" Architecture)" in
    amd64|arm64|all) ;;
    *) echo "FAIL: unexpected Architecture" >&2; exit 1 ;;
esac

dpkg-deb -x "$DEB" "$WORK/root"
[ -x "$WORK/root/usr/bin/sigmaos-dpkg-genbuildinfo" ] \
    || { echo "FAIL: sigmaos-dpkg-genbuildinfo binary missing/not executable" >&2; exit 1; }
[ -f "$WORK/root/usr/share/doc/sigmaos-dpkg-genbuildinfo/copyright" ] \
    || { echo "FAIL: copyright missing" >&2; exit 1; }
[ -f "$WORK/root/usr/share/doc/sigmaos-dpkg-genbuildinfo/changelog.Debian.gz" ] \
    || { echo "FAIL: changelog.Debian.gz missing" >&2; exit 1; }

"$WORK/root/usr/bin/sigmaos-dpkg-genbuildinfo" --help >/dev/null \
    || { echo "FAIL: packaged binary --help failed" >&2; exit 1; }

DEB2="$("${ROOT}/scripts/build-deb.sh" --debug --version="9.9.9-1" --output="$WORK" | tail -1)"
[ "$(dpkg-deb --field "$DEB2" Version)" = "9.9.9-1" ] \
    || { echo "FAIL: version override" >&2; exit 1; }

echo "PASS: sigmaos-dpkg-genbuildinfo .deb builds and runs --help"
