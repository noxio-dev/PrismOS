#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# ports/xf86-input-evdev -- upstream xf86-input-evdev 2.11.0 for PrismOS.
#
# Builds evdev_drv.so against libevdev, mtdev, and the xorg-server 21.1.12 SDK.

set -e

HERE=$(cd "$(dirname "$0")" && pwd)
REPO=$(cd "$HERE/../../.." && pwd)
BUILD_DIR=$REPO/build
SRC=$BUILD_DIR/xorg-src
WORK=$BUILD_DIR/xf86-input-evdev-native
SYSROOT=$BUILD_DIR/xorg-native/sysroot
PREFIX=${PRISM_PREFIX:-$BUILD_DIR/toolchain/usr}
CC=$REPO/usr/ports/libdrm/prism-cc
JOBS=${JOBS:-$(nproc 2>/dev/null || echo 4)}

VER=2.11.0
TARBALL=xf86-input-evdev-$VER.tar.xz
SHA256=730022de934cc366bb12439daf202a7bfff52a028cf4573e457642e25a071315
URL=https://xorg.freedesktop.org/releases/individual/driver/$TARBALL
SD=$SRC/xf86-input-evdev-$VER

XSERVER_SRC=$SRC/xorg-server-21.1.12
XSERVER_OBJ=$BUILD_DIR/xserver-out/obj/build

say() {
	printf '[xf86-input-evdev/%s] %s\n' "$1" "$2"
}

die() {
	printf 'ports/xf86-input-evdev: %s\n' "$1" >&2
	exit 1
}

do_fetch() {
	mkdir -p "$SRC"
	if [ ! -f "$SRC/$TARBALL" ]; then
		say fetch "downloading $URL"
		curl -fL -o "$SRC/$TARBALL" "$URL" || die "failed to download $URL"
	fi
	got=$(sha256sum "$SRC/$TARBALL" | awk '{print $1}')
	[ "$got" = "$SHA256" ] || die "sha256 mismatch for $TARBALL: got $got, expected $SHA256"
	say fetch "$TARBALL sha256 $got"

	if [ ! -d "$SD" ]; then
		say fetch "extracting $TARBALL"
		tar -xf "$SRC/$TARBALL" -C "$SRC"
	fi

	if ! sh "$SD/config.sub" x86_64-prismos >/dev/null 2>&1; then
		sed -i 's/freebsd\*/freebsd* | prismos*/' "$SD/config.sub"
		sh "$SD/config.sub" x86_64-prismos >/dev/null 2>&1 || die "failed to teach config.sub about x86_64-prismos"
	fi
	# PrismOS has no libudev; HAVE_LIBUDEV is optional in src/evdev.c
	sed -i 's/as_fn_error \$? "Package requirements (libudev) were not met/true "#/' "$SD/configure"
	say fetch "sources ready ($SD)"
}

setup_xorg_pc() {
	mkdir -p "$WORK/pkgconfig"
	# Generate a local xorg-server.pc pointing to the xserver source & build headers
	cat > "$WORK/pkgconfig/xorg-server.pc" <<EOF
prefix=/usr
exec_prefix=\${prefix}
libdir=\${exec_prefix}/lib
includedir=\${prefix}/include
datarootdir=\${prefix}/share
moduledir=\${exec_prefix}/lib/xorg/modules
sdkdir=\${prefix}/include/xorg
sysconfigdir=\${datarootdir}/X11/xorg.conf.d

abi_ansic=0.4
abi_videodrv=25.2
abi_xinput=24.4
abi_extension=10.0

Name: xorg-server
Description: Modular X.Org X Server
Version: 21.1.12
Requires.private: pixman-1 >= 0.27.2
Cflags: -I$XSERVER_OBJ/include -I$XSERVER_SRC/include -I$XSERVER_SRC/hw/xfree86/common -I$XSERVER_SRC/hw/xfree86/os-support -I$XSERVER_SRC/hw/xfree86/os-support/bus -I$XSERVER_SRC/mi -I$XSERVER_SRC/render -I$XSERVER_SRC/randr -I$XSERVER_SRC/Xext -I$XSERVER_SRC/Xi -I$XSERVER_SRC/present -I$XSERVER_SRC/dbe -I$XSERVER_SRC/dix -fvisibility=hidden
Libs: -L\${libdir}
EOF
}

do_build() {
	[ -x "$CC" ] || die "missing $CC"
	[ -d "$XSERVER_SRC" ] || die "missing xorg-server source at $XSERVER_SRC (run make xserver first)"
	[ -d "$XSERVER_OBJ" ] || die "missing xorg-server build at $XSERVER_OBJ (run make xserver first)"

	setup_xorg_pc

	rm -rf "$WORK/build"
	mkdir -p "$WORK/build"

	HOST_BUILD=$(sh "$REPO/usr/ports/toolchain/guess.sh" "$SD/config.guess")
	PC_PATH="$WORK/pkgconfig:$SYSROOT/usr/lib/pkgconfig:$SYSROOT/usr/share/pkgconfig"

	say build "configure --host=x86_64-prismos"
	(cd "$WORK/build" && env \
		PRISM_PREFIX="$PREFIX" \
		CC="$CC" \
		AR="$PREFIX/bin/x86_64-prismos-ar" \
		RANLIB="$PREFIX/bin/x86_64-prismos-ranlib" \
		NM="$PREFIX/bin/x86_64-prismos-nm" \
		STRIP="$PREFIX/bin/x86_64-prismos-strip" \
		CFLAGS="-O2 -fPIC" \
		CPPFLAGS="-I$SYSROOT/usr/include -I$XSERVER_OBJ/include -I$XSERVER_SRC/include -I$XSERVER_SRC/hw/xfree86/common -I$XSERVER_SRC/hw/xfree86/os-support -I$XSERVER_SRC/hw/xfree86/os-support/bus -I$XSERVER_SRC/mi -I$XSERVER_SRC/miext/damage -I$XSERVER_SRC/render -I$XSERVER_SRC/randr -I$XSERVER_SRC/Xext -I$XSERVER_SRC/Xi -I$XSERVER_SRC/present -I$XSERVER_SRC/dbe -I$XSERVER_SRC/dix" \
		LDFLAGS="-L$SYSROOT/usr/lib" \
		PKG_CONFIG=pkg-config \
		PKG_CONFIG_PATH="$PC_PATH" \
		PKG_CONFIG_LIBDIR="$PC_PATH" \
		PKG_CONFIG_SYSROOT_DIR="$SYSROOT" \
		lt_cv_deplibs_check_method=pass_all \
		"$SD/configure" \
			--build="$HOST_BUILD" \
			--host=x86_64-prismos \
			--prefix=/usr \
			--with-xorg-module-dir=/usr/lib/xorg/modules \
			--disable-shared \
			--enable-static \
			--disable-dependency-tracking \
			--disable-selective-werror) \
		> "$WORK/configure.log" 2>&1 \
		|| { tail -n 40 "$WORK/configure.log" >&2; die "configure failed (log: $WORK/configure.log)"; }

	say build "make -j$JOBS"
	PRISM_PREFIX="$PREFIX" make -C "$WORK/build" -j"$JOBS" > "$WORK/build.log" 2>&1 \
		|| { tail -n 40 "$WORK/build.log" >&2; die "build failed (log: $WORK/build.log)"; }

	say build "link evdev_drv.so -> $SYSROOT/usr/lib/xorg/modules/input/evdev_drv.so"
	mkdir -p "$SYSROOT/usr/lib/xorg/modules/input" "$SYSROOT/usr/share/X11/xorg.conf.d"
	PRISM_PREFIX="$PREFIX" "$CC" -shared \
		-o "$SYSROOT/usr/lib/xorg/modules/input/evdev_drv.so" \
		"$WORK/build/src/"*.o \
		"$SYSROOT/usr/lib/libevdev.a" "$SYSROOT/usr/lib/libmtdev.a"

	cp "$SD/10-evdev.conf" "$SYSROOT/usr/share/X11/xorg.conf.d/10-evdev.conf"

	DRV="$SYSROOT/usr/lib/xorg/modules/input/evdev_drv.so"
	[ -f "$DRV" ] || die "evdev_drv.so was not produced at $DRV"
	say build "built $DRV"
}

case "${1:-all}" in
	fetch) do_fetch ;;
	build) do_build ;;
	all)   do_fetch; do_build ;;
	*)     die "unknown command: $1" ;;
esac
