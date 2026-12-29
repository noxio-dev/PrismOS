#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# Port of xauth 1.1.5 for x86_64-prismos.
# Stages build/xauth-out/usr/bin/xauth.

set -eu

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
B="$REPO/build"

PREFIX="$B/toolchain/usr"
SYSROOT="$B/xorg-native/sysroot"
SRC="$B/xorg-src"
WORK="$B/xauth-native"
OUT="$B/xauth-out"

TARGET=x86_64-prismos
DYNCC="$REPO/usr/ports/xserver/prism-dyncc"
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8

MIRROR="https://xorg.freedesktop.org/releases/individual"
TAR="xauth-1.1.5.tar.xz"
DIR="xauth-1.1.5"

say() { printf '[xauth/%s] %s\n' "$1" "$2"; }
die() { echo "ports/xauth: $*" >&2; exit 1; }

fetch() {
	mkdir -p "$SRC"
	if [ ! -f "$SRC/$TAR" ]; then
		say fetch "downloading $TAR"
		curl -fsSL -o "$SRC/$TAR.part" "$MIRROR/app/$TAR" \
			|| die "failed to download $TAR"
		mv "$SRC/$TAR.part" "$SRC/$TAR"
	fi
	if [ ! -d "$SRC/$DIR" ]; then
		tar -xf "$SRC/$TAR" -C "$SRC"
	fi

	good="$SRC/libX11-1.8.10/config.sub"
	[ -f "$good" ] || good=$(find "$SRC" -maxdepth 2 -name config.sub -exec grep -l 'prismos\*' {} \; 2>/dev/null | head -n 1)
	[ -n "$good" ] || die "no prismos-aware config.sub found"
	[ -f "$SRC/$DIR/config.sub" ] && cp "$good" "$SRC/$DIR/config.sub"
	say fetch "sources ready"
}

build() {
	sd="$SRC/$DIR"
	[ -f "$sd/configure" ] || die "missing $sd/configure"
	[ -d "$SYSROOT/usr/include/X11" ] || die "X11 headers missing: $SYSROOT"

	rm -rf "$WORK" "$OUT"
	mkdir -p "$WORK" "$OUT"
	cd "$WORK"

	BUILD=$(sh "$REPO/usr/ports/toolchain/guess.sh" "$sd/config.guess")
	say xauth "configure --host=$TARGET"
	env \
		CC="$DYNCC" \
		AR="$PREFIX/bin/$TARGET-ar" \
		RANLIB="$PREFIX/bin/$TARGET-ranlib" \
		NM="$PREFIX/bin/$TARGET-nm" \
		STRIP="$PREFIX/bin/$TARGET-strip" \
		CFLAGS="-O2" \
		CPPFLAGS="-I$SYSROOT/usr/include" \
		LDFLAGS="-L$SYSROOT/usr/lib" \
		LIBS="-lxcb -lXau" \
		PKG_CONFIG=pkg-config \
		PKG_CONFIG_LIBDIR="$SYSROOT/usr/lib/pkgconfig:$SYSROOT/usr/share/pkgconfig" \
		PKG_CONFIG_SYSROOT_DIR="$SYSROOT" \
	"$sd/configure" \
		--build="$BUILD" --host="$TARGET" --prefix=/usr \
		--disable-dependency-tracking --disable-nls --disable-rpath \
		> "$WORK/configure.log" 2>&1 \
		|| { tail -n 40 "$WORK/configure.log" >&2; die "configure failed"; }

	say xauth "make -j$JOBS"
	make -j"$JOBS" > "$WORK/build.log" 2>&1 \
		|| { tail -n 40 "$WORK/build.log" >&2; die "build failed"; }

	say xauth "make install"
	make install DESTDIR="$OUT" > "$WORK/install.log" 2>&1 \
		|| { tail -n 40 "$WORK/install.log" >&2; die "install failed"; }

	[ -x "$OUT/usr/bin/xauth" ] || die "xauth binary missing"
	chmod 755 "$OUT/usr/bin/xauth"
	say done "staged $OUT/usr/bin/xauth ($(wc -c < "$OUT/usr/bin/xauth") bytes)"
}

fetch
build
say done "xauth is ready"
