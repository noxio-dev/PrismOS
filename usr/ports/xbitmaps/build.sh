#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# Port of xbitmaps (X11 bitmap headers + xbitmaps.pc) for x86_64-prismos.
#
# Installs the headers and pkg-config file into build/xorg-native/sysroot.

set -eu

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
export B="$REPO/build"
PREFIX="$B/toolchain/usr"
TARGET=x86_64-prismos
SYSROOT="$B/xorg-native/sysroot"
export PRISM_PREFIX="$PREFIX"
export PRISM_PORTSYS="$SYSROOT"
SRC="$B/xorg-src"
WORK="$B/xbitmaps-native"

JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8

say() { printf '[xbitmaps/%s] %s\n' "$1" "$2"; }
die() { echo "ports/xbitmaps: $*" >&2; exit 1; }

MIRROR="https://xorg.freedesktop.org/releases/individual"
XBITMAPS_VER="1.1.4"
XBITMAPS_TAR="xbitmaps-${XBITMAPS_VER}.tar.xz"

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
	fetch_tar "$MIRROR/data/$XBITMAPS_TAR" "$XBITMAPS_TAR"
	extract_tar "$XBITMAPS_TAR" "xbitmaps-${XBITMAPS_VER}"
	say fetch "sources ready"
}

do_install() {
	p=xbitmaps
	sd="$SRC/xbitmaps-${XBITMAPS_VER}"
	mkdir -p "$WORK/$p" "$SYSROOT"
	cd "$WORK/$p"
	BUILD=$(sh "$REPO/usr/ports/toolchain/guess.sh" "$(for g in "$sd/config.guess" "$sd/build-aux/config.guess"; do [ -f "$g" ] && { echo "$g"; break; }; done)")

	say "$p" "configure --host=$TARGET --prefix=/usr"
	env PKG_CONFIG=pkg-config \
	    PKG_CONFIG_LIBDIR="$SYSROOT/usr/lib/pkgconfig:$SYSROOT/usr/share/pkgconfig" \
	    PKG_CONFIG_SYSROOT_DIR="$SYSROOT" \
	"$sd/configure" \
		--build="$BUILD" --host="$TARGET" --prefix=/usr \
		> "$WORK/$p-configure.log" 2>&1 \
		|| { tail -n 40 "$WORK/$p-configure.log" >&2; die "$p configure failed (log: $WORK/$p-configure.log)"; }

	say "$p" "make install DESTDIR=$SYSROOT"
	make -j"$JOBS" install DESTDIR="$SYSROOT" > "$WORK/$p-install.log" 2>&1 \
		|| { tail -n 30 "$WORK/$p-install.log" >&2; die "$p install failed (log: $WORK/$p-install.log)"; }

	say "$p" "installed into $SYSROOT"
}

do_fetch
do_install