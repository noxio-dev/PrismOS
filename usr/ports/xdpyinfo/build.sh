#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# Port of xdpyinfo 1.3.4 for x86_64-prismos.
# Also builds libXtst 1.2.5 (its xtst.pc dependency) into the shared Xorg
# sysroot, then stages build/xdpyinfo-out/usr/bin/xdpyinfo.

set -eu

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
B="$REPO/build"

PREFIX="$B/toolchain/usr"
SYSROOT="$B/xorg-native/sysroot"
SRC="$B/xorg-src"
WORK="$B/xdpyinfo-native"
OUT="$B/xdpyinfo-out"

TARGET=x86_64-prismos
DYNCC="$REPO/usr/ports/xserver/prism-dyncc"
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8

MIRROR="https://xorg.freedesktop.org/releases/individual"
XTST_TAR="libXtst-1.2.5.tar.xz"
XTST_DIR="libXtst-1.2.5"
XDPYINFO_TAR="xdpyinfo-1.3.4.tar.xz"
XDPYINFO_DIR="xdpyinfo-1.3.4"

say() { printf '[xdpyinfo/%s] %s\n' "$1" "$2"; }
die() { echo "ports/xdpyinfo: $*" >&2; exit 1; }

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
}

teach_config_sub() {
	good="$SRC/libX11-1.8.10/config.sub"
	[ -f "$good" ] || good=$(find "$SRC" -maxdepth 2 -name config.sub -exec grep -l 'prismos\*' {} \; 2>/dev/null | head -n 1)
	[ -n "$good" ] || die "no prismos-aware config.sub found"
	for sub in "$SRC/$XTST_DIR/config.sub" "$SRC/$XDPYINFO_DIR/config.sub"; do
		[ -f "$sub" ] && cp "$good" "$sub"
	done
}

do_fetch() {
	fetch_tar "$MIRROR/lib/$XTST_TAR" "$XTST_TAR"
	fetch_tar "$MIRROR/app/$XDPYINFO_TAR" "$XDPYINFO_TAR"
	extract_tar "$XTST_TAR" "$XTST_DIR"
	extract_tar "$XDPYINFO_TAR" "$XDPYINFO_DIR"
	teach_config_sub
	say fetch "sources ready"
}

build_xtst() {
	sd="$SRC/$XTST_DIR"
	[ -f "$sd/configure" ] || die "missing $sd/configure"
	[ -d "$SYSROOT/usr/include/X11" ] || die "X11 headers missing: $SYSROOT"

	sed -i 's/lt_prog_compiler_can_build_shared=no/lt_prog_compiler_can_build_shared=yes/g; /prismos/!s/linux\*)/linux*|prismos*)/g; /prismos/!s/linux\* |/linux* | prismos* |/g' "$sd/configure"

	rm -rf "$WORK/libXtst"
	mkdir -p "$WORK/libXtst" "$SYSROOT"
	cd "$WORK/libXtst"

	BUILD=$(sh "$REPO/usr/ports/toolchain/guess.sh" "$sd/config.guess")
	say libXtst "configure --host=$TARGET"
	env \
		PRISM_PREFIX="$PREFIX" \
		PRISM_PORTSYS="$SYSROOT" \
		CC="$DYNCC" \
		AR="$PREFIX/bin/$TARGET-ar" \
		RANLIB="$PREFIX/bin/$TARGET-ranlib" \
		NM="$PREFIX/bin/$TARGET-nm" \
		STRIP="$PREFIX/bin/$TARGET-strip" \
		CFLAGS="-O2 -fPIC" \
		CPPFLAGS="-I$SYSROOT/usr/include" \
		LDFLAGS="-L$SYSROOT/usr/lib" \
		PKG_CONFIG=pkg-config \
		PKG_CONFIG_LIBDIR="$SYSROOT/usr/lib/pkgconfig:$SYSROOT/usr/share/pkgconfig" \
		PKG_CONFIG_SYSROOT_DIR="$SYSROOT" \
	"$sd/configure" \
		--build="$BUILD" --host="$TARGET" --prefix=/usr \
		--enable-shared --enable-static --disable-dependency-tracking \
		--disable-nls --disable-rpath \
		> "$WORK/libXtst-configure.log" 2>&1 \
		|| { tail -n 40 "$WORK/libXtst-configure.log" >&2; die "libXtst configure failed"; }

	say libXtst "make -j$JOBS"
	make -j"$JOBS" > "$WORK/libXtst-build.log" 2>&1 \
		|| { tail -n 40 "$WORK/libXtst-build.log" >&2; die "libXtst build failed"; }

	say libXtst "make install"
	make install DESTDIR="$SYSROOT" > "$WORK/libXtst-install.log" 2>&1 \
		|| { tail -n 40 "$WORK/libXtst-install.log" >&2; die "libXtst install failed"; }
	find "$SYSROOT/usr/lib" -name '*.la' -delete 2>/dev/null || true

	[ -f "$SYSROOT/usr/lib/pkgconfig/xtst.pc" ] || die "xtst.pc was not installed"
	say libXtst "installed into $SYSROOT"
}

build_xdpyinfo() {
	sd="$SRC/$XDPYINFO_DIR"
	[ -f "$sd/configure" ] || die "missing $sd/configure"

	rm -rf "$WORK/xdpyinfo" "$OUT"
	mkdir -p "$WORK/xdpyinfo" "$OUT"
	cd "$WORK/xdpyinfo"

	BUILD=$(sh "$REPO/usr/ports/toolchain/guess.sh" "$sd/config.guess")
	say xdpyinfo "configure --host=$TARGET"
	env \
		PRISM_PREFIX="$PREFIX" \
		PRISM_PORTSYS="$SYSROOT" \
		CC="$DYNCC" \
		AR="$PREFIX/bin/$TARGET-ar" \
		RANLIB="$PREFIX/bin/$TARGET-ranlib" \
		NM="$PREFIX/bin/$TARGET-nm" \
		STRIP="$PREFIX/bin/$TARGET-strip" \
		CFLAGS="-O2" \
		CPPFLAGS="-I$SYSROOT/usr/include" \
		LDFLAGS="-L$SYSROOT/usr/lib" \
		LIBS="-lXau" \
		PKG_CONFIG=pkg-config \
		PKG_CONFIG_LIBDIR="$SYSROOT/usr/lib/pkgconfig:$SYSROOT/usr/share/pkgconfig" \
		PKG_CONFIG_SYSROOT_DIR="$SYSROOT" \
	"$sd/configure" \
		--build="$BUILD" --host="$TARGET" --prefix=/usr \
		--disable-dependency-tracking --disable-nls --disable-rpath \
		--without-xinerama --without-dga --without-xf86misc --without-dmx \
		> "$WORK/xdpyinfo-configure.log" 2>&1 \
		|| { tail -n 40 "$WORK/xdpyinfo-configure.log" >&2; die "xdpyinfo configure failed"; }

	say xdpyinfo "make -j$JOBS"
	make -j"$JOBS" > "$WORK/xdpyinfo-build.log" 2>&1 \
		|| { tail -n 40 "$WORK/xdpyinfo-build.log" >&2; die "xdpyinfo build failed"; }

	say xdpyinfo "make install"
	make install DESTDIR="$OUT" > "$WORK/xdpyinfo-install.log" 2>&1 \
		|| { tail -n 40 "$WORK/xdpyinfo-install.log" >&2; die "xdpyinfo install failed"; }

	[ -x "$OUT/usr/bin/xdpyinfo" ] || die "xdpyinfo binary missing"
	chmod 755 "$OUT/usr/bin/xdpyinfo"
	say done "staged $OUT/usr/bin/xdpyinfo ($(wc -c < "$OUT/usr/bin/xdpyinfo") bytes)"
}

do_fetch
build_xtst
build_xdpyinfo

say done "xdpyinfo is ready"
