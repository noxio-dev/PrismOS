#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# Port of the X keyboard tools for x86_64-prismos: setxkbmap (choose a layout)
# and xmodmap (remap single keys), as static PIEs like ports/xkbcomp.
#
#   build/xkbtools-out/usr/bin/{setxkbmap,xmodmap}
#
# Needs `make xcore xkbcvtfile` (libX11, libxkbfile).

set -eu

HERE=$(cd "$(dirname "$0")" && pwd)
REPO=$(cd "$HERE/../../.." && pwd)
B=$REPO/build
PREFIX=$B/toolchain/usr
TARGET=x86_64-prismos
SYSROOT=$B/xorg-native/sysroot
SRC=$B/xorg-src
WORK=$B/xkbtools-native
OUT=$B/xkbtools-out
CC=$REPO/usr/ports/libdrm/prism-cc
MIRROR=https://xorg.freedesktop.org/releases/individual/app

SETXKBMAP=setxkbmap-1.3.5
SETXKBMAP_SHA256=360193cecc93f906d8383a8fb5c1f3a7eed35e6ced0e118a64ee56ae13c88cac
XMODMAP=xmodmap-1.0.12
XMODMAP_SHA256=fc54b9b5bbf2ae58ba8f9d42bd051c41c7438377400c42c17d7496d19e1bb3ce

JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8

say() { printf '[xkbtools/%s] %s\n' "$1" "$2"; }
die() { echo "ports/xkbtools: $*" >&2; exit 1; }

fetch() { # name sha256: fresh, verified sources in $WORK/src
	tar=$SRC/$1.tar.xz
	mkdir -p "$SRC" "$WORK/src"
	if [ ! -f "$tar" ]; then
		say fetch "$1.tar.xz"
		curl -fsSL --retry 3 -o "$tar.part" "$MIRROR/$1.tar.xz" || die "$1: the download failed"
		mv "$tar.part" "$tar"
	fi
	echo "$2  $tar" | sha256sum -c --quiet - || die "$1.tar.xz: wrong checksum (delete it to fetch it again)"
	tar -xf "$tar" -C "$WORK/src"
	# a config.sub that knows the prismos OS word
	cp "$SRC/libX11-1.8.10/config.sub" "$WORK/src/$1/config.sub"
}

build() { # name program "pkg-config modules"
	sd=$WORK/src/$1
	mkdir -p "$WORK/$2"
	cflags=$(pkg-config --cflags $3)
	libs=$(pkg-config --static --libs $3)
	v=$(echo "$2" | tr a-z A-Z)
	say "$2" "configure, make"
	( cd "$WORK/$2" \
		&& env CC="$CC" "${v}_CFLAGS=$cflags" "${v}_LIBS=$libs" \
			"$sd/configure" --host=$TARGET --build="$(sh "$REPO/usr/ports/toolchain/guess.sh" "$sd/config.guess")" \
			--prefix=/usr --disable-selective-werror --disable-dependency-tracking \
		&& make -j"$JOBS" ) > "$WORK/$2.log" 2>&1 \
		|| { tail -n 40 "$WORK/$2.log" >&2; die "$2: build failed (log: $WORK/$2.log)"; }
	install -m 755 "$WORK/$2/$2" "$OUT/usr/bin/$2"
	"$PREFIX/bin/$TARGET-strip" "$OUT/usr/bin/$2"
}

[ -x "$PREFIX/bin/$TARGET-gcc" ] || die "no toolchain in $PREFIX -- run \`make mlibc\` first"
export PRISM_PREFIX="$PREFIX" PRISM_PORTSYS="$SYSROOT" PATH="$PREFIX/bin:$PATH"
unset PKG_CONFIG_PATH
export PKG_CONFIG_SYSROOT_DIR="$SYSROOT"
export PKG_CONFIG_LIBDIR="$SYSROOT/usr/share/pkgconfig:$SYSROOT/usr/lib/pkgconfig"
pkg-config --exists x11 xkbfile xproto || die "libX11 or libxkbfile is missing -- run \`make xcore xkbcvtfile\`"

rm -rf "$WORK" "$OUT"
mkdir -p "$OUT/usr/bin"
fetch "$SETXKBMAP" "$SETXKBMAP_SHA256"
fetch "$XMODMAP" "$XMODMAP_SHA256"
patch -s -p1 -d "$WORK/src/$SETXKBMAP" < "$HERE/setxkbmap-no-xrandr.patch" || die "the setxkbmap patch does not apply"
build "$SETXKBMAP" setxkbmap "xkbfile x11"
build "$XMODMAP" xmodmap "x11 xproto"

for p in setxkbmap xmodmap; do
	"$TARGET-readelf" -hW "$OUT/usr/bin/$p" | grep -q 'DYN' || die "$p is not a PIE"
	"$TARGET-readelf" -lW "$OUT/usr/bin/$p" | grep -q INTERP && die "$p is not static"
	say verify "$p ok ($(wc -c < "$OUT/usr/bin/$p") bytes)"
done
