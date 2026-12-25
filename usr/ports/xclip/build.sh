#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# Port of xclip (the X clipboard from the shell) for x86_64-prismos, as a
# static PIE like ports/xkbtools.
#
#   build/xclip-out/usr/bin/xclip
#
# Needs `make xcore libxaw` (libX11, libXmu).  Three C files: compiled
# directly, upstream's configure would need autoconf to be generated first.

set -eu

HERE=$(cd "$(dirname "$0")" && pwd)
REPO=$(cd "$HERE/../../.." && pwd)
B=$REPO/build
PREFIX=$B/toolchain/usr
TARGET=x86_64-prismos
SYSROOT=$B/xorg-native/sysroot
SRC=$B/xorg-src
WORK=$B/xclip-native
OUT=$B/xclip-out
CC=$REPO/usr/ports/libdrm/prism-cc

VERSION=0.13
SHA256=ca5b8804e3c910a66423a882d79bf3c9450b875ac8528791fb60ec9de667f758
URL=https://github.com/astrand/xclip/archive/refs/tags/$VERSION.tar.gz

say() { printf '[xclip/%s] %s\n' "$1" "$2"; }
die() { echo "ports/xclip: $*" >&2; exit 1; }

[ -x "$PREFIX/bin/$TARGET-gcc" ] || die "no toolchain in $PREFIX -- run \`make mlibc\` first"
export PRISM_PREFIX="$PREFIX" PRISM_PORTSYS="$SYSROOT" PATH="$PREFIX/bin:$PATH"
unset PKG_CONFIG_PATH
export PKG_CONFIG_SYSROOT_DIR="$SYSROOT"
export PKG_CONFIG_LIBDIR="$SYSROOT/usr/share/pkgconfig:$SYSROOT/usr/lib/pkgconfig"
pkg-config --exists xmu x11 || die "libX11 or libXmu is missing -- run \`make xcore libxaw\`"

rm -rf "$WORK" "$OUT"
mkdir -p "$SRC" "$WORK" "$OUT/usr/bin"
tar=$SRC/xclip-$VERSION.tar.gz
if [ ! -f "$tar" ]; then
	say fetch "xclip-$VERSION.tar.gz"
	curl -fsSL --retry 3 -o "$tar.part" "$URL" || die "the download failed"
	mv "$tar.part" "$tar"
fi
echo "$SHA256  $tar" | sha256sum -c --quiet - || die "$tar: wrong checksum (delete it to fetch it again)"
tar -xf "$tar" -C "$WORK"

say build "xclip $VERSION"
( cd "$WORK/xclip-$VERSION" \
	&& "$CC" -O2 -DPACKAGE_NAME='"xclip"' -DPACKAGE_VERSION="\"$VERSION\"" \
		$(pkg-config --cflags xmu x11) -o xclip xclip.c xclib.c xcprint.c \
		$(pkg-config --static --libs xmu x11) ) > "$WORK/build.log" 2>&1 \
	|| { tail -n 40 "$WORK/build.log" >&2; die "build failed (log: $WORK/build.log)"; }
install -m 755 "$WORK/xclip-$VERSION/xclip" "$OUT/usr/bin/xclip"
"$TARGET-strip" "$OUT/usr/bin/xclip"

"$TARGET-readelf" -hW "$OUT/usr/bin/xclip" | grep -q 'DYN' || die "xclip is not a PIE"
"$TARGET-readelf" -lW "$OUT/usr/bin/xclip" | grep -q INTERP && die "xclip is not static"
say verify "xclip ok ($(wc -c < "$OUT/usr/bin/xclip") bytes)"
