#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# Port of twm (Tab Window Manager) for x86_64-prismos.
#
# Uses the existing X11 libraries from build/xorg-native/sysroot
# and stages twm into build/twm-out.

set -eu

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
export B="$REPO/build"

PREFIX="$B/toolchain/usr"
TARGET=x86_64-prismos
SYSROOT="$B/xorg-native/sysroot"

export PRISM_PREFIX="$PREFIX"
export PRISM_PORTSYS="$SYSROOT"

SRC="$B/xorg-src"
WORK="$B/twm-native"
OUT="$B/twm-out"

DYNCC="$REPO/usr/ports/xserver/prism-dyncc"

JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8

say() { printf '[twm/%s] %s\n' "$1" "$2"; }
die() { echo "ports/twm: $*" >&2; exit 1; }

MIRROR="https://xorg.freedesktop.org/releases/individual/app"
TWM_TAR="twm-1.0.12.tar.xz"
TWM_DIR="twm-1.0.12"

fetch_tar() {
	url=$1
	tar=$2

	mkdir -p "$SRC"

	if [ ! -f "$SRC/$tar" ]; then
		say fetch "downloading $tar"
		curl -fsSL -o "$SRC/$tar.part" "$url" \
			|| die "failed to download $url"
		mv "$SRC/$tar.part" "$SRC/$tar"
	fi
}

extract_tar() {
	tar=$1
	dir=$2

	if [ ! -d "$SRC/$dir" ]; then
		tar -xf "$SRC/$tar" -C "$SRC"
	fi

	# Use the updated config.sub from the already-built X11 sources.
	if [ -f "$SRC/libX11-1.8.10/config.sub" ]; then
		for sub in \
			"$SRC/$dir/config.sub" \
			"$SRC/$dir/build-aux/config.sub"
		do
			if [ -f "$sub" ]; then
				chmod u+w "$sub"
				cp "$SRC/libX11-1.8.10/config.sub" "$sub"
			fi
		done
	fi
}

do_fetch() {
	fetch_tar "$MIRROR/$TWM_TAR" "$TWM_TAR"
	extract_tar "$TWM_TAR" "$TWM_DIR"
	say fetch "sources ready"
}

do_build() {
	p=twm
	sd="$SRC/$TWM_DIR"

	[ -d "$SYSROOT/usr/include/X11" ] \
		|| die "X11 headers missing from $SYSROOT/usr/include"

	for lib in libX11.so libXt.so libXmu.so libxcb.so libXau.so; do
		[ -f "$SYSROOT/usr/lib/$lib" ] \
			|| die "$lib missing from sysroot"
	done

	mkdir -p "$WORK/$p" "$OUT"
	cd "$WORK/$p"

	# Install application defaults in PrismOS's X11 configuration directory.
	if [ -f "$sd/src/Makefile.in" ]; then
		sed -i \
			's|^rcdir =.*|rcdir = /etc/X11/app-defaults|' \
			"$sd/src/Makefile.in"
	fi

	guess=""
	for g in "$sd/config.guess" "$sd/build-aux/config.guess"; do
		if [ -f "$g" ]; then
			guess=$g
			break
		fi
	done

	[ -n "$guess" ] || die "config.guess not found"

	BUILD=$(sh "$REPO/usr/ports/toolchain/guess.sh" "$guess")

	say "$p" "configure --host=$TARGET"

	env \
		CC="$DYNCC" \
		AR="$PREFIX/bin/$TARGET-ar" \
		RANLIB="$PREFIX/bin/$TARGET-ranlib" \
		NM="$PREFIX/bin/$TARGET-nm" \
		STRIP="$PREFIX/bin/$TARGET-strip" \
		CFLAGS="-O2" \
		CPPFLAGS="-I$SYSROOT/usr/include" \
		LDFLAGS="-L$SYSROOT/usr/lib" \
		LIBS="-lXrender -lXmu -lXt -lXext -lX11 -lxcb -lXau -lSM -lICE" \
		PKG_CONFIG=pkg-config \
		PKG_CONFIG_LIBDIR="$SYSROOT/usr/lib/pkgconfig:$SYSROOT/usr/share/pkgconfig" \
		PKG_CONFIG_SYSROOT_DIR="$SYSROOT" \
	"$sd/configure" \
		--build="$BUILD" \
		--host="$TARGET" \
		--prefix=/usr \
		--disable-dependency-tracking \
		--disable-nls \
		--disable-rpath \
		> "$WORK/$p-configure.log" 2>&1 \
		|| {
			tail -n 50 "$WORK/$p-configure.log" >&2
			die "$p configure failed (log: $WORK/$p-configure.log)"
		}

	say "$p" "make -j$JOBS"

	make -j"$JOBS" \
		> "$WORK/$p-build.log" 2>&1 \
		|| {
			tail -n 50 "$WORK/$p-build.log" >&2
			die "$p build failed (log: $WORK/$p-build.log)"
		}

	say "$p" "make install"

	make install DESTDIR="$OUT" \
		> "$WORK/$p-install.log" 2>&1 \
		|| {
			tail -n 40 "$WORK/$p-install.log" >&2
			die "$p install failed (log: $WORK/$p-install.log)"
		}

	[ -x "$OUT/usr/bin/twm" ] \
		|| die "twm binary missing"

	# Keep the system menu useful on the PrismOS desktop.  TWM loads this
	# system.twmrc when the user has no personal ~/.twmrc.
	mkdir -p "$OUT/etc/X11/app-defaults"
	cp "$REPO/usr/ports/twm/system.twmrc" \
		"$OUT/etc/X11/app-defaults/system.twmrc"

	say "$p" "staged $OUT/usr/bin/twm ($(wc -c < "$OUT/usr/bin/twm") bytes)"

	if [ -d "$OUT/etc/X11/app-defaults" ]; then
		say "$p" "application defaults installed"
	fi
}

do_fetch
do_build

say done "twm is ready"
