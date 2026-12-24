#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# Port of glxgears (mesa-demos 9.0.0) for x86_64-prismos.
# Stages build/glxgears-out/usr/bin/glxgears.

set -eu

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
B="$REPO/build"

PREFIX="$B/toolchain/usr"
SYSROOT="$B/xorg-native/sysroot"
SRC="$B/xorg-src"
WORK="$B/glxgears-native"
OUT="$B/glxgears-out"

DYNCC="$REPO/usr/ports/xserver/prism-dyncc"
VER=9.0.0
URL="https://gitlab.freedesktop.org/mesa/demos/-/raw/mesa-demos-$VER/src/xdemos/glxgears.c"

say() { printf '[glxgears/%s] %s\n' "$1" "$2"; }
die() { echo "ports/glxgears: $*" >&2; exit 1; }

fetch() {
	mkdir -p "$SRC"
	[ -f "$SRC/glxgears-$VER.c" ] && return 0
	say fetch "downloading glxgears.c ($VER)"
	curl -fsSL -o "$SRC/glxgears-$VER.c.part" "$URL" \
		|| die "failed to download $URL"
	mv "$SRC/glxgears-$VER.c.part" "$SRC/glxgears-$VER.c"
}

build() {
	[ -f "$SYSROOT/usr/include/GL/gl.h" ] || die "GL headers missing in $SYSROOT (run make mesa)"
	[ -f "$SYSROOT/usr/include/X11/Xlib.h" ] || die "X11 headers missing in $SYSROOT"

	rm -rf "$WORK" "$OUT"
	mkdir -p "$WORK" "$OUT/usr/bin"

	export PRISM_PREFIX="$PREFIX" PRISM_PORTSYS="$SYSROOT"
	say compile "glxgears.c"
	"$DYNCC" -O2 -I"$SYSROOT/usr/include" -c "$SRC/glxgears-$VER.c" \
		-o "$WORK/glxgears.o" > "$WORK/compile.log" 2>&1 \
		|| { tail -n 40 "$WORK/compile.log" >&2; die "compile failed"; }
	say link "glxgears"
	"$DYNCC" -o "$OUT/usr/bin/glxgears" "$WORK/glxgears.o" \
		"$SYSROOT/usr/lib/libGL.so" "$SYSROOT/usr/lib/libX11.so" \
		"$SYSROOT/usr/lib/libXext.so" -lm > "$WORK/link.log" 2>&1 \
		|| { tail -n 40 "$WORK/link.log" >&2; die "link failed"; }

	[ -x "$OUT/usr/bin/glxgears" ] || die "glxgears binary missing"
	chmod 755 "$OUT/usr/bin/glxgears"
	say done "staged $OUT/usr/bin/glxgears ($(wc -c < "$OUT/usr/bin/glxgears") bytes)"
}

fetch
build
say done "glxgears is ready"
