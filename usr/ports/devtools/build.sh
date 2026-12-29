#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# The small tools the graphical ports run while they are built, for the dev
# image: msgfmt (msgfmt.py), which merges the translations into the .desktop
# files.
#
# Usage: sh usr/ports/devtools/build.sh
set -e

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
OUT=$REPO/build/devtools-out

rm -rf "$OUT"; mkdir -p "$OUT/usr/bin"
install -m 755 "$REPO/usr/ports/devtools/msgfmt.py" "$OUT/usr/bin/msgfmt"
echo "[devtools] $OUT"
