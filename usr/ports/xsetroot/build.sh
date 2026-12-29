#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# Port of xsetroot for x86_64-prismos.
#
# Stages the xsetroot binary into build/xsetroot-out/usr/bin/xsetroot.

set -eu

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
export B="$REPO/build"
PREFIX="$B/toolchain/usr"
TARGET=x86_64-prismos
SYSROOT="$B/xorg-native/sysroot"
export PRISM_PREFIX="$PREFIX"
export PRISM_PORTSYS="$SYSROOT"
SRC="$B/xorg-src"
WORK="$B/xsetroot-native"
OUT="$B/xsetroot-out"
DYNCC="$REPO/usr/ports/xserver/prism-dyncc"

JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8

say() { printf '[xsetroot/%s] %s\n' "$1" "$2"; }
die() { echo "ports/xsetroot: $*" >&2; exit 1; }

MIRROR="https://xorg.freedesktop.org/releases/individual"
XSETROOT_VER="1.1.1"
XSETROOT_TAR="xsetroot-${XSETROOT_VER}.tar.gz"

fetch_tar() {
	url=$1
	tar=$2
	mkdir -p "$SRC"
	if [ ! -f "$SRC/$tar" ]; then
		say fetch "downloading $tar"
		curl -fsSL -o "$SRC/$tar.part" "$url" || die "failed to download $url"
		mv "$SRC/$tar.part" "$SRC/$tar"
	fi
}

extract_tar() {
	tar=$1
	dir=$2
	if [ ! -d "$SRC/$dir" ]; then
		tar -xf "$SRC/$tar" -C "$SRC"
	fi
	chmod -R u+w "$SRC/$dir" 2>/dev/null || true
	for sub in "$SRC/$dir/config.sub" "$SRC/$dir/build-aux/config.sub"; do
		if [ -f "$sub" ] && [ -f "$SRC/libX11-1.8.10/config.sub" ]; then
			chmod u+w "$sub" 2>/dev/null || true
			cp "$SRC/libX11-1.8.10/config.sub" "$sub"
		fi
	done
}

do_fetch() {
	fetch_tar "$MIRROR/app/$XSETROOT_TAR" "$XSETROOT_TAR"
	extract_tar "$XSETROOT_TAR" "xsetroot-${XSETROOT_VER}"
	say fetch "sources ready"
}

do_app() {
	p=xsetroot
	sd="$SRC/xsetroot-${XSETROOT_VER}"
	rm -rf "$OUT"
	mkdir -p "$WORK/$p" "$OUT"
	cd "$WORK/$p"
	sed -i '/prismos/!s/linux\*)/linux*|prismos*)/g; /prismos/!s/linux\* |/linux* | prismos* |/g' "$sd/configure"
	BUILD=$(sh "$REPO/usr/ports/toolchain/guess.sh" "$(for g in "$sd/config.guess" "$sd/build-aux/config.guess"; do [ -f "$g" ] && { echo "$g"; break; }; done)")
	X11_STACK="-lXcursor -lXrender -lXfixes -lXmu -lXt -lSM -lICE -lXext -lX11 -lxcb -lXau"

	say "$p" "configure --host=$TARGET (CC=prism-dyncc)"
	env CC="$DYNCC" \
	    AR="$PREFIX/bin/$TARGET-ar" \
	    RANLIB="$PREFIX/bin/$TARGET-ranlib" \
	    NM="$PREFIX/bin/$TARGET-nm" \
	    STRIP="$PREFIX/bin/$TARGET-strip" \
	    CFLAGS="-O2" \
	    CPPFLAGS="-I$SYSROOT/usr/include" \
	    LDFLAGS="-L$SYSROOT/usr/lib" \
	    PKG_CONFIG=pkg-config \
	    PKG_CONFIG_LIBDIR="$SYSROOT/usr/lib/pkgconfig:$SYSROOT/usr/share/pkgconfig" \
	    PKG_CONFIG_SYSROOT_DIR="$SYSROOT" \
	"$sd/configure" \
		--build="$BUILD" --host="$TARGET" --prefix=/usr \
		--disable-dependency-tracking \
		> "$WORK/$p-configure.log" 2>&1 \
		|| { tail -n 40 "$WORK/$p-configure.log" >&2; die "$p configure failed (log: $WORK/$p-configure.log)"; }

	say "$p" "make -j$JOBS"
	make -j"$JOBS" LIBS="$X11_STACK" XSETROOT_LIBS="$X11_STACK" > "$WORK/$p-build.log" 2>&1 \
		|| { tail -n 40 "$WORK/$p-build.log" >&2; die "$p build failed (log: $WORK/$p-build.log)"; }

	make install DESTDIR="$OUT" > "$WORK/$p-install.log" 2>&1 \
		|| { tail -n 30 "$WORK/$p-install.log" >&2; die "$p install failed (log: $WORK/$p-install.log)"; }

	[ -x "$OUT/usr/bin/xsetroot" ] || die "xsetroot binary missing"
	say "$p" "staged $OUT/usr/bin/xsetroot ($(wc -c < "$OUT/usr/bin/xsetroot") bytes)"
}

do_fetch
do_app