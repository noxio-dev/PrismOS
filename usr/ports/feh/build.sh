#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# Port of feh for x86_64-prismos.

set -eu

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
export B="$REPO/build"
PREFIX="$B/toolchain/usr"
TARGET=x86_64-prismos
SYSROOT="$B/xorg-native/sysroot"
export PRISM_PREFIX="$PREFIX"
export PRISM_PORTSYS="$SYSROOT"
SRC="$B/xorg-src"
WORK="$B/feh-native"
OUT="$B/feh-out"
DYNCC="$REPO/usr/ports/xserver/prism-dyncc"

JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8

say() { printf '[feh/%s] %s\n' "$1" "$2"; }
die() { echo "ports/feh: $*" >&2; exit 1; }

FEH_VER="3.10.3"
FEH_TAR="feh-${FEH_VER}.tar.bz2"
FEH_URL="https://feh.finalrewind.org/${FEH_TAR}"

mkdir -p "$SRC"
if [ ! -f "$SRC/$FEH_TAR" ]; then
	say fetch "downloading $FEH_TAR"
	curl -fsSL -o "$SRC/$FEH_TAR.part" "$FEH_URL" || die "failed to download $url"
	mv "$SRC/$FEH_TAR.part" "$SRC/$FEH_TAR"
fi

rm -rf "$WORK" "$OUT"
mkdir -p "$WORK" "$OUT"
tar -xf "$SRC/$FEH_TAR" -C "$WORK"
sd="$WORK/feh-${FEH_VER}"

FEH_CPPFLAGS="-I$SYSROOT/usr/include -DHAVE_LIBPNG -DHAVE_LIBJPEG -DPACKAGE=\\\"feh\\\" -DVERSION=\\\"${FEH_VER}\\\" -DPREFIX=\\\"/usr\\\""
FEH_LDLIBS="-lImlib2 -lfreetype -lX11-xcb -lX11 -lXext -lxcb-shm -lxcb -lXau -lpng -ljpeg -lz -lm"

say build "compiling feh ${FEH_VER} with prism-dyncc"
make -C "$sd" -j"$JOBS" \
	CC="$DYNCC" \
	PREFIX=/usr \
	curl=0 \
	exif=0 \
	magic=0 \
	inotify=0 \
	xinerama=0 \
	CPPFLAGS="$FEH_CPPFLAGS" \
	CFLAGS="-O2 -fPIC" \
	LDFLAGS="-L$SYSROOT/usr/lib" \
	LDLIBS="$FEH_LDLIBS" \
	> "$WORK/build.log" 2>&1 \
	|| { tail -n 50 "$WORK/build.log" >&2; die "feh build failed (log: $WORK/build.log)"; }

mkdir -p "$OUT/usr/bin" "$OUT/usr/share/feh/fonts"
cp "$sd/src/feh" "$OUT/usr/bin/feh"
cp "$sd/share/fonts/"* "$OUT/usr/share/feh/fonts/"
say install "staged to $OUT/usr/bin/feh and $OUT/usr/share/feh/fonts"