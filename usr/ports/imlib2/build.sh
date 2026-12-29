#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# Port of imlib2 for x86_64-prismos.
#
# Installs Imlib2 headers, shared/static libs, loaders, and .pc into build/xorg-native/sysroot.

set -eu

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
export B="$REPO/build"
PREFIX="$B/toolchain/usr"
TARGET=x86_64-prismos
SYSROOT="$B/xorg-native/sysroot"
export PRISM_PREFIX="$PREFIX"
export PRISM_PORTSYS="$SYSROOT"
SRC="$B/xorg-src"
WORK="$B/imlib2-native"
DYNCC="$REPO/usr/ports/xserver/prism-dyncc"

JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8

say() { printf '[imlib2/%s] %s\n' "$1" "$2"; }
die() { echo "ports/imlib2: $*" >&2; exit 1; }

IMLIB2_VER="1.12.3"
IMLIB2_TAR="imlib2-${IMLIB2_VER}.tar.xz"
IMLIB2_URL="https://downloads.sourceforge.net/project/enlightenment/imlib2-src/${IMLIB2_VER}/${IMLIB2_TAR}"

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
	fetch_tar "$IMLIB2_URL" "$IMLIB2_TAR"
	extract_tar "$IMLIB2_TAR" "imlib2-${IMLIB2_VER}"
	say fetch "sources ready"
}

do_build() {
	p=imlib2
	sd="$SRC/imlib2-${IMLIB2_VER}"
	mkdir -p "$WORK/$p" "$SYSROOT"
	cd "$WORK/$p"

	sed -i 's/lt_prog_compiler_can_build_shared=no/lt_prog_compiler_can_build_shared=yes/g; /prismos/!s/linux\*)/linux*|prismos*)/g; /prismos/!s/linux\* |/linux* | prismos* |/g' "$sd/configure"
	BUILD=$(sh "$REPO/usr/ports/toolchain/guess.sh" "$(for g in "$sd/config.guess" "$sd/build-aux/config.guess"; do [ -f "$g" ] && { echo "$g"; break; }; done)")

	say "$p" "configure --host=$TARGET --prefix=/usr"
    env CC="$DYNCC" \
	    AR="$PREFIX/bin/$TARGET-ar" \
	    RANLIB="$PREFIX/bin/$TARGET-ranlib" \
	    NM="$PREFIX/bin/$TARGET-nm" \
	    STRIP="$PREFIX/bin/$TARGET-strip" \
	    CFLAGS="-O2 -fPIC" \
	    CPPFLAGS="-I$SYSROOT/usr/include" \
	    LDFLAGS="-L$SYSROOT/usr/lib" \
	    LIBS="-lxcb -lXau" \
	    X_CFLAGS="-I$SYSROOT/usr/include" \
	    X_LIBS="-L$SYSROOT/usr/lib -lX11 -lxcb -lXau" \
	    PKG_CONFIG=pkg-config \
	    PKG_CONFIG_LIBDIR="$SYSROOT/usr/lib/pkgconfig:$SYSROOT/usr/share/pkgconfig" \
	    PKG_CONFIG_SYSROOT_DIR="$SYSROOT" \
	"$sd/configure" \
		--build="$BUILD" --host="$TARGET" --prefix=/usr \
		--enable-shared --enable-static --disable-dependency-tracking \
		--with-x \
		--x-includes="$SYSROOT/usr/include" \
		--x-libraries="$SYSROOT/usr/lib" \
		--without-id3 --without-gif --without-tiff --without-webp \
		--without-heif --without-j2k --without-svg --without-ps --without-raw \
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

do_fetch
do_build