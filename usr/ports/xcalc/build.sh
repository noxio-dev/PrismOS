#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# Port of xcalc (and its X11/Xt/Xaw dependencies: libICE, libSM, libXt,
# libXext, libXmu, libXrender, libXpm, libXaw, libXfixes, libXi)
# for x86_64-prismos.
#
# Installs the libraries (shared + static) into build/xorg-native/sysroot
# and stages the xcalc binary into build/xcalc-out/usr/bin/xcalc.

set -eu

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
export B="$REPO/build"
PREFIX="$B/toolchain/usr"
TARGET=x86_64-prismos
SYSROOT="$B/xorg-native/sysroot"
export PRISM_PREFIX="$PREFIX"
export PRISM_PORTSYS="$SYSROOT"
SRC="$B/xorg-src"
WORK="$B/xcalc-native"
OUT="$B/xcalc-out"
CC="$REPO/usr/ports/libdrm/prism-cc"
DYNCC="$REPO/usr/ports/xserver/prism-dyncc"

JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8

say() { printf '[xcalc/%s] %s\n' "$1" "$2"; }
die() { echo "ports/xcalc: $*" >&2; exit 1; }

MIRROR="https://xorg.freedesktop.org/releases/individual"

ICE_TAR="libICE-1.1.1.tar.xz"
SM_TAR="libSM-1.2.4.tar.xz"
XT_TAR="libXt-1.3.0.tar.xz"
XEXT_TAR="libXext-1.3.6.tar.xz"
XMU_TAR="libXmu-1.2.1.tar.xz"
XRENDER_TAR="libXrender-0.9.11.tar.xz"
XPM_TAR="libXpm-3.5.17.tar.xz"
XAW_TAR="libXaw-1.0.16.tar.xz"
XFIXES_TAR="libXfixes-6.0.1.tar.xz"
XI_TAR="libXi-1.8.2.tar.xz"
XCALC_VER="1.1.3"
XCALC_TAR="xcalc-${XCALC_VER}.tar.xz"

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
	for sub in "$SRC/$dir/config.sub" "$SRC/$dir/build-aux/config.sub"; do
		if [ -f "$sub" ] && [ -f "$SRC/libX11-1.8.10/config.sub" ]; then
			cp "$SRC/libX11-1.8.10/config.sub" "$sub"
		fi
	done
}

do_fetch() {
	fetch_tar "$MIRROR/lib/$ICE_TAR" "$ICE_TAR"
	fetch_tar "$MIRROR/lib/$SM_TAR" "$SM_TAR"
	fetch_tar "$MIRROR/lib/$XT_TAR" "$XT_TAR"
	fetch_tar "$MIRROR/lib/$XEXT_TAR" "$XEXT_TAR"
	fetch_tar "$MIRROR/lib/$XMU_TAR" "$XMU_TAR"
	fetch_tar "$MIRROR/lib/$XRENDER_TAR" "$XRENDER_TAR"
	fetch_tar "$MIRROR/lib/$XPM_TAR" "$XPM_TAR"
	fetch_tar "$MIRROR/lib/$XAW_TAR" "$XAW_TAR"
	fetch_tar "$MIRROR/lib/$XFIXES_TAR" "$XFIXES_TAR"
	fetch_tar "$MIRROR/lib/$XI_TAR" "$XI_TAR"
	fetch_tar "$MIRROR/app/$XCALC_TAR" "$XCALC_TAR"

	extract_tar "$ICE_TAR" "libICE-1.1.1"
	extract_tar "$SM_TAR" "libSM-1.2.4"
	extract_tar "$XT_TAR" "libXt-1.3.0"
	extract_tar "$XEXT_TAR" "libXext-1.3.6"
	extract_tar "$XMU_TAR" "libXmu-1.2.1"
	extract_tar "$XRENDER_TAR" "libXrender-0.9.11"
	extract_tar "$XPM_TAR" "libXpm-3.5.17"
	extract_tar "$XAW_TAR" "libXaw-1.0.16"
	extract_tar "$XFIXES_TAR" "libXfixes-6.0.1"
	extract_tar "$XI_TAR" "libXi-1.8.2"
	extract_tar "$XCALC_TAR" "xcalc-${XCALC_VER}"
	say fetch "sources ready"
}

cross_lib() {
	p=$1
	sd=$2
	# one processor there: once is enough (xeyes and libxaw make the same)
	if [ "$(uname -s)" = PrismOS ] && [ -f "$SYSROOT/usr/lib/$p.so" ]; then return 0; fi
	shift 2
	mkdir -p "$WORK/$p" "$SYSROOT"
	cd "$WORK/$p"
	sed -i 's/lt_prog_compiler_can_build_shared=no/lt_prog_compiler_can_build_shared=yes/g; /prismos/!s/linux\*)/linux*|prismos*)/g; /prismos/!s/linux\* |/linux* | prismos* |/g' "$sd/configure"
	find "$sd" -maxdepth 3 \( -name aclocal.m4 -o -name configure -o -name Makefile.in \) -exec touch {} + 2>/dev/null || true
	BUILD=$(sh "$REPO/usr/ports/toolchain/guess.sh" "$(for g in "$sd/config.guess" "$sd/build-aux/config.guess"; do [ -f "$g" ] && { echo "$g"; break; }; done)")
	if [ -f "$SYSROOT/usr/lib/libSM.a" ] || [ -f "$SYSROOT/usr/lib/libSM.so" ]; then
		XLIBS="-lSM -lICE -lxcb -lXau"
	else
		XLIBS="-lxcb -lXau"
	fi
	say "$p" "configure --host=$TARGET --enable-shared --enable-static"
	env CC="$DYNCC" \
	    AR="$PREFIX/bin/$TARGET-ar" \
	    RANLIB="$PREFIX/bin/$TARGET-ranlib" \
	    NM="$PREFIX/bin/$TARGET-nm" \
	    STRIP="$PREFIX/bin/$TARGET-strip" \
	    CC_FOR_BUILD="${CC_FOR_BUILD:-cc}" \
	    CFLAGS="-O2 -fPIC" \
	    CPPFLAGS="-I$SYSROOT/usr/include" \
	    LDFLAGS="-L$SYSROOT/usr/lib" \
	    LIBS="$XLIBS" \
	    PKG_CONFIG=pkg-config \
	    PKG_CONFIG_LIBDIR="$SYSROOT/usr/lib/pkgconfig:$SYSROOT/usr/share/pkgconfig" \
	    PKG_CONFIG_SYSROOT_DIR="$SYSROOT" \
	"$sd/configure" \
		--build="$BUILD" --host="$TARGET" --prefix=/usr \
		--enable-shared --enable-static --disable-dependency-tracking \
		--disable-nls --disable-rpath \
		"$@" \
		> "$WORK/$p-configure.log" 2>&1 \
		|| { tail -n 40 "$WORK/$p-configure.log" >&2; die "$p configure failed (log: $WORK/$p-configure.log)"; }
	say "$p" "make -j$JOBS"
	make -j"$JOBS" > "$WORK/$p-build.log" 2>&1 \
		|| { tail -n 40 "$WORK/$p-build.log" >&2; die "$p build failed (log: $WORK/$p-build.log)"; }
	make install DESTDIR="$SYSROOT" > "$WORK/$p-install.log" 2>&1 \
		|| { tail -n 30 "$WORK/$p-install.log" >&2; die "$p install failed (log: $WORK/$p-install.log)"; }
	find "$SYSROOT/usr/lib" -name '*.la' -exec rm -f {} + 2>/dev/null || true
	say "$p" "installed into $SYSROOT"
}

do_app() {
	p=xcalc
	sd="$SRC/xcalc-${XCALC_VER}"
	rm -rf "$OUT"
	mkdir -p "$WORK/$p" "$OUT"
	cd "$WORK/$p"
	sed -i '/prismos/!s/linux\*)/linux*|prismos*)/g; /prismos/!s/linux\* |/linux* | prismos* |/g' "$sd/configure"
	BUILD=$(sh "$REPO/usr/ports/toolchain/guess.sh" "$(for g in "$sd/config.guess" "$sd/build-aux/config.guess"; do [ -f "$g" ] && { echo "$g"; break; }; done)")
	X11_STACK="-lXaw -lXpm -lXmu -lXt -lSM -lICE -lXrender -lXfixes -lXi -lXext -lxkbfile -lX11 -lxkbfile -lX11 -lXt -lSM -lICE -lxcb -lXau -lm"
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
		--with-appdefaultdir=/etc/X11/app-defaults \
		--disable-dependency-tracking \
		> "$WORK/$p-configure.log" 2>&1 \
		|| { tail -n 40 "$WORK/$p-configure.log" >&2; die "$p configure failed (log: $WORK/$p-configure.log)"; }
	say "$p" "make -j$JOBS"
	make -j"$JOBS" LIBS="$X11_STACK" XCALC_LIBS="$X11_STACK" APPDEFS_LIBS="$X11_STACK" > "$WORK/$p-build.log" 2>&1 \
		|| { tail -n 40 "$WORK/$p-build.log" >&2; die "$p build failed (log: $WORK/$p-build.log)"; }
	make install DESTDIR="$OUT" > "$WORK/$p-install.log" 2>&1 \
		|| { tail -n 30 "$WORK/$p-install.log" >&2; die "$p install failed (log: $WORK/$p-install.log)"; }

	# Fallback if autotools ignored --with-appdefaultdir and staged under $OUT/$SYSROOT/...
	if [ ! -d "$OUT/etc/X11/app-defaults" ] && [ -d "$OUT$SYSROOT/usr/share/X11/app-defaults" ]; then
		mkdir -p "$OUT/etc/X11/app-defaults"
		cp -a "$OUT$SYSROOT/usr/share/X11/app-defaults/." "$OUT/etc/X11/app-defaults/"
	fi
	rm -rf "$OUT/home"

	[ -x "$OUT/usr/bin/xcalc" ] || die "xcalc binary missing"
	say "$p" "staged $OUT/usr/bin/xcalc ($(wc -c < "$OUT/usr/bin/xcalc") bytes)"
}

do_fetch
cross_lib libICE "$SRC/libICE-1.1.1"
cross_lib libSM "$SRC/libSM-1.2.4" --without-libuuid
cross_lib libXt "$SRC/libXt-1.3.0" --enable-malloc0returnsnull=no
cross_lib libXext "$SRC/libXext-1.3.6" --enable-malloc0returnsnull=no
cross_lib libXmu "$SRC/libXmu-1.2.1"
cross_lib libXrender "$SRC/libXrender-0.9.11" --enable-malloc0returnsnull=no
cross_lib libXpm "$SRC/libXpm-3.5.17" --disable-open-zfile
cross_lib libXaw "$SRC/libXaw-1.0.16"
cross_lib libXfixes "$SRC/libXfixes-6.0.1"
cross_lib libXi "$SRC/libXi-1.8.2" --enable-malloc0returnsnull=no
do_app