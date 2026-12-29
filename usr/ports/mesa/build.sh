#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# Port of Mesa 24.3.4 (software OpenGL / GLX) for x86_64-prismos.
#
# Built as a small part of Mesa: platform x11, gallium softpipe only,
# glx=dri, no EGL/GLES/GBM/Vulkan/LLVM/glvnd.  This gives libGL.so.1
# (direct + indirect GLX), libgallium-24.3.4.so (the DRI swrast/KMS
# driver) and libglapi.so.0.  Installed into the shared Xorg sysroot
# build/xorg-native/sysroot, with headers and gl.pc/dri.pc for later
# builds.  Also installs usr/lib/dri/swrast_dri.so, the "dril" stub the X
# server dlopen()s to initialize GLX: it only lists framebuffer configs.
# Rendering is done client-side by libGL + libgallium; indirect contexts
# (Xorg +iglx) are not supported by this stub.
#
# Two small libraries Mesa's GLX needs are built first into the same
# sysroot, the way ports/xdpyinfo builds libXtst:
#   libxshmfence 1.3.3   fences for DRI3
#   libXxf86vm   1.1.6   XFree86 VidMode, used by libGL's direct GLX
#
# patches/mesa-24.3.4-prismos.patch teaches Mesa __prismos__ (not
# __linux__) where it takes its Linux branches: detect_os.h, loader,
# futex, os_file/os_socket/u_process, drm-uapi headers, and adds
# 'prismos' to system_has_kms_drm so the DRI2/DRI3 and swrast-KMS code
# is compiled.
#
# Usage:
#   sh ports/mesa/build.sh               # every stage, in order
#   sh ports/mesa/build.sh stage <name>  # fetch deps setup build install verify
#   sh ports/mesa/build.sh list
#
# Environment / flags: --prefix --src --sysroot --jobs,
#   MESA_VER (24.3.4), MESA_MIRROR, MESA_MIRROR2.
set -e

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
PREFIX=$REPO/build/toolchain/usr
SRC=$REPO/build/xorg-src
SYSROOT=$REPO/build/xorg-native/sysroot
WORK=$REPO/build/mesa-native
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8

MESA_VER=${MESA_VER:-24.3.4}
MESA_MIRROR=${MESA_MIRROR:-https://archive.mesa3d.org}
MESA_MIRROR2=${MESA_MIRROR2:-https://mesa.freedesktop.org/archive}
D=mesa-$MESA_VER

XSHMFENCE_VER=1.3.3
XSHMFENCE_TAR=libxshmfence-$XSHMFENCE_VER.tar.xz
XSHMFENCE_DIR=libxshmfence-$XSHMFENCE_VER
XXF86VM_VER=1.1.6
XXF86VM_TAR=libXxf86vm-$XXF86VM_VER.tar.xz
XXF86VM_DIR=libXxf86vm-$XXF86VM_VER
XORG_LIB_MIRROR=${XORG_LIB_MIRROR:-https://xorg.freedesktop.org/releases/individual/lib}

TARGET=x86_64-prismos
SYSROOT_T=$PREFIX/$TARGET
DYNCC=$REPO/usr/ports/xserver/prism-dyncc
CC=$REPO/usr/ports/mesa/prism-cc
PORT=$REPO/usr/ports/mesa
STAGE=all

while [ $# -gt 0 ]; do
	case "$1" in
	--prefix)  PREFIX=$2; SYSROOT_T=$2/$TARGET; shift 2 ;;
	--src)     SRC=$2; shift 2 ;;
	--sysroot) SYSROOT=$2; shift 2 ;;
	--jobs)    JOBS=$2; shift 2 ;;
	stage)     STAGE=$2; shift 2 ;;
	list)      echo "fetch deps setup build install verify"; exit 0 ;;
	*) echo "usage: $0 [--prefix dir] [--src dir] [--sysroot dir] [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
	esac
done

say() { printf '[mesa/%s] %s\n' "$1" "$2"; }
die() { echo "ports/mesa: $*" >&2; exit 1; }

fetch_tar() { # file url [url ...]
	f=$1
	shift
	for url in "$@"; do
		for resume in "-C -" "" ""; do
			if curl -sS -fL --retry 3 $resume -o "$f.part" "$url" \
				&& tar tf "$f.part" >/dev/null 2>&1; then
				mv "$f.part" "$f"
				return 0
			fi
			rm -f "$f.part"
			sleep 2
		done
	done
	die "$f: the download failed or is not a tarball (drop it into $SRC by hand to go offline)"
}

need_toolchain() {
	[ -x "$PREFIX/bin/x86_64-prismos-gcc" ] \
		|| die "no toolchain in $PREFIX -- run \`make mlibc\` first"
	[ -f "$SYSROOT_T/usr/lib/libc.so" ] \
		|| die "no libc.so in $SYSROOT_T -- run \`make mlibc\` first"
	[ -f "$REPO/build/cxx-out/libstdc++.so.6" ] || [ -f "$PREFIX/$TARGET/lib/libstdc++.so.6" ] \
		|| die "no libstdc++.so.6 -- run \`make cxx\` first"
	[ -x "$CC" ] || die "no $CC"
	[ -x "$DYNCC" ] || die "no $DYNCC"
	export PRISM_PREFIX=$PREFIX PRISM_PORTSYS=$SYSROOT
	export PATH="$PREFIX/bin:$PATH"
	unset PKG_CONFIG_PATH
	export PKG_CONFIG_LIBDIR=$SYSROOT/usr/lib/pkgconfig:$SYSROOT/usr/share/pkgconfig
	export PKG_CONFIG_SYSROOT_DIR=$SYSROOT
}

teach_config_sub() {
	good=$SRC/libX11-1.8.10/config.sub
	[ -f "$good" ] || good=$(find "$SRC" -maxdepth 2 -name config.sub \
		-exec grep -l 'prismos\*' {} \; 2>/dev/null | head -n 1)
	[ -n "$good" ] || die "no prismos-aware config.sub found (build x11/libX11 first)"
	for sub in "$SRC/$XSHMFENCE_DIR/config.sub" "$SRC/$XXF86VM_DIR/config.sub"; do
		[ -f "$sub" ] && cp "$good" "$sub"
	done
}

# ---- stage: fetch -------------------------------------------------------------
do_fetch() {
	command -v patch >/dev/null || die "no patch on the host"
	mkdir -p "$SRC" "$WORK"
	cd "$SRC"
	for t in "$XSHMFENCE_TAR|$XORG_LIB_MIRROR/$XSHMFENCE_TAR" \
		 "$XXF86VM_TAR|$XORG_LIB_MIRROR/$XXF86VM_TAR"; do
		f=${t%%|*}; u=${t#*|}
		[ -f "$f" ] || { say fetch "downloading $f"; fetch_tar "$f" "$u"; }
	done
	for d in "$XSHMFENCE_DIR|$XSHMFENCE_TAR" "$XXF86VM_DIR|$XXF86VM_TAR"; do
		dir=${d%%|*}; tar=${d#*|}
		[ -d "$dir" ] || { say fetch "extracting $tar"; tar xf "$tar"; }
	done
	teach_config_sub

	if [ ! -d "$D" ]; then
		f=
		for ext in tar.xz tar.gz; do
			[ -f "$D.$ext" ] && { f=$D.$ext; break; }
		done
		if [ -n "$f" ] && ! tar tf "$f" >/dev/null 2>&1; then
			say fetch "$f: not a readable tarball, refetching"
			rm -f "$f"; f=
		fi
		if [ -z "$f" ]; then
			f=$D.tar.xz
			say fetch "$f"
			fetch_tar "$f" "$MESA_MIRROR/$f" "$MESA_MIRROR2/$f"
		fi
		say fetch "extracting $f"
		tar xf "$f"
	fi
	patch=$PORT/patches/$D-prismos.patch
	[ -f "$patch" ] || die "no $patch"
	# a tree patched before the swrast_dri.so hunks: start over
	if [ -f "$D/.prismos-patched" ] \
		&& ! grep -q __prismos__ "$D/src/gallium/targets/dril/dril_target.c"; then
		say fetch "$D: stale patch revision -- re-extracting"
		[ -f "$D.tar.xz" ] || [ -f "$D.tar.gz" ] \
			|| die "stale $SRC/$D and no tarball: remove it and run stage fetch"
		rm -rf "$D"
		tar xf "$D".tar.[xg]z
	fi
	if [ -f "$D/.prismos-patched" ]; then
		say fetch "$D: prismos patch already in place"
	else
		patch -d "$D" -p1 --no-backup-if-mismatch < "$patch" >/dev/null \
			|| die "$D: the prismos patch does not apply"
		: > "$D/.prismos-patched"
		say fetch "$D: prismos patch applied"
	fi
	say fetch "sources ready"
}

# ---- stage: deps (libxshmfence, libXxf86vm) -----------------------------------
build_autotools_lib() {
	dir=$1
	name=$2
	shift 2
	sd="$SRC/$dir"
	[ -f "$sd/configure" ] || die "missing $sd/configure"
	# libtool's configure probe cannot detect our custom linker as a
	# shared-library linker; force it on, as ports/xdpyinfo does for
	# libXtst, and let prismos match the linux patterns.
	sed -i 's/lt_prog_compiler_can_build_shared=no/lt_prog_compiler_can_build_shared=yes/g; /prismos/!s/linux\*)/linux*|prismos*)/g; /prismos/!s/linux\* |/linux* | prismos* |/g' "$sd/configure"
	rm -rf "$WORK/$name"
	mkdir -p "$WORK/$name"
	cd "$WORK/$name"
	BUILD=$(sh "$REPO/usr/ports/toolchain/guess.sh" "$sd/config.guess")
	say "$name" "configure --host=$TARGET"
	env \
		CC="$DYNCC" \
		AR="$PREFIX/bin/$TARGET-ar" \
		RANLIB="$PREFIX/bin/$TARGET-ranlib" \
		NM="$PREFIX/bin/$TARGET-nm" \
		STRIP="$PREFIX/bin/$TARGET-strip" \
		CFLAGS="-O2 -fPIC" \
		CPPFLAGS="-I$SYSROOT/usr/include" \
		LDFLAGS="-L$SYSROOT/usr/lib" \
		PKG_CONFIG=pkg-config \
		"$sd/configure" --build="$BUILD" --host="$TARGET" --prefix=/usr \
		--enable-shared --enable-static --disable-dependency-tracking \
		--disable-rpath "$@" \
		> "$WORK/$name-configure.log" 2>&1 \
		|| { tail -n 40 "$WORK/$name-configure.log" >&2; die "$name configure failed"; }
	make -j"$JOBS" > "$WORK/$name-build.log" 2>&1 \
		|| { tail -n 40 "$WORK/$name-build.log" >&2; die "$name build failed"; }
	make install DESTDIR="$SYSROOT" > "$WORK/$name-install.log" 2>&1 \
		|| { tail -n 40 "$WORK/$name-install.log" >&2; die "$name install failed"; }
	find "$SYSROOT/usr/lib" -name '*.la' -delete 2>/dev/null || true
	# xshmfence.pc substitutes the sysroot's absolute include path from
	# xproto's Cflags; drop it so the .pc stays relocatable.
	sed -i "s|-I$SYSROOT/usr/include||g" \
		"$SYSROOT/usr/lib/pkgconfig/$name.pc" 2>/dev/null || true
	say "$name" "installed into $SYSROOT"
}

do_deps() {
	need_toolchain
	for m in xproto x11 xext xextproto xf86vidmodeproto x11-xcb xcb xcb-glx xcb-shm \
		 xcb-dri2 xcb-dri3 xcb-present xcb-randr xcb-sync xfixes \
		 dri2proto glproto libdrm pixman-1; do
		pkg-config --exists "$m" || die "pkg-config cannot find '$m' in $SYSROOT"
	done
	build_autotools_lib "$XSHMFENCE_DIR" xshmfence --disable-nls
	build_autotools_lib "$XXF86VM_DIR" xxf86vm --disable-nls --disable-malloc0returnsnull
	pkg-config --exists xshmfence || die "xshmfence.pc missing after build"
	pkg-config --exists xxf86vm || die "xxf86vm.pc missing after build"
	say deps "xshmfence $XSHMFENCE_VER and libXxf86vm $XXF86VM_VER ready"
}

# ---- stage: setup -------------------------------------------------------------
do_setup() {
	need_toolchain
	command -v meson >/dev/null || die "no meson on the host"
	command -v ninja >/dev/null || die "no ninja on the host"
	[ -f "$SRC/$D/meson.build" ] || die "no $SRC/$D -- run stage fetch first"
	mkdir -p "$WORK"

	# Mesa's build scripts need Python Mako (the dev image of PrismOS has it).
	if ! python3 -c 'import mako' >/dev/null 2>&1 && ! "$WORK/venv/bin/python" -c 'import mako' >/dev/null 2>&1; then
		[ -x "$WORK/venv/bin/python" ] || python3 -m venv --system-site-packages "$WORK/venv" \
			|| die "cannot create Python venv in $WORK/venv"
		"$WORK/venv/bin/pip" install --quiet mako \
			|| die "cannot install Mako into $WORK/venv"
	fi
	[ ! -d "$WORK/venv" ] || export PATH="$WORK/venv/bin:$PATH"
	export PKG_CONFIG_SYSROOT_DIR=$SYSROOT
	export PKG_CONFIG_LIBDIR=$SYSROOT/usr/lib/pkgconfig:$SYSROOT/usr/share/pkgconfig

	nm=$PREFIX/bin/$TARGET-nm
	{
		echo "[binaries]"
		echo "c = '$CC'"
		echo "cpp = '$CC'"
		echo "ar = '$PREFIX/bin/$TARGET-ar'"
		echo "ranlib = '$PREFIX/bin/$TARGET-ranlib'"
		echo "strip = '$PREFIX/bin/$TARGET-strip'"
		[ -x "$nm" ] && echo "nm = '$nm'"
		echo "pkg-config = 'pkg-config'"
		echo
		echo "[host_machine]"
		echo "system = 'prismos'"
		echo "cpu_family = 'x86_64'"
		echo "cpu = 'x86_64'"
		echo "endian = 'little'"
		echo
		echo "[properties]"
		echo "needs_exe_wrapper = true"
		echo "pkg_config_libdir = ['$SYSROOT/usr/lib/pkgconfig', '$SYSROOT/usr/share/pkgconfig']"
	} > "$WORK/cross.txt"

	say setup "meson setup (cross, prefix /usr, softpipe, glx=dri, direct)"
	rm -rf "$WORK/build"
	meson setup "$WORK/build" "$SRC/$D" --cross-file "$WORK/cross.txt" \
		--prefix=/usr --libdir=lib --buildtype=release \
		-Db_lundef=false \
		-Dplatforms=x11 \
		-Dgallium-drivers=softpipe \
		-Dglx=dri -Dglx-direct=true \
		-Degl=disabled -Dgles1=disabled -Dgles2=disabled \
		-Dglvnd=disabled -Dgbm=disabled \
		-Dvulkan-drivers= -Dllvm=disabled -Ddraw-use-llvm=false \
		-Dexpat=disabled -Dxmlconfig=disabled -Dvalgrind=disabled \
		-Dzstd=disabled -Dshader-cache=disabled \
		-Dxlib-lease=disabled \
		-Dbuild-tests=false -Dtools= \
		-Dzlib=enabled -Dlegacy-x11=none \
		> "$WORK/setup.log" 2>&1 \
		|| { tail -n 40 "$WORK/setup.log" >&2; die "meson setup failed"; }
	say setup "configured"
}

# ---- stage: build -------------------------------------------------------------
do_build() {
	need_toolchain
	[ -f "$WORK/build/build.ninja" ] || die "not configured -- run stage setup first"
	[ ! -d "$WORK/venv" ] || export PATH="$WORK/venv/bin:$PATH"
	say build "ninja -j$JOBS"
	ninja -C "$WORK/build" -j"$JOBS" > "$WORK/build.log" 2>&1 \
		|| { tail -n 40 "$WORK/build.log" >&2; die "build failed (log: $WORK/build.log)"; }
	[ -f "$WORK/build/src/glx/libGL.so.1.2.0" ] || die "no libGL.so after build"
	[ -f "$WORK/build/src/gallium/targets/dri/libgallium-$MESA_VER.so" ] \
		|| die "no libgallium-$MESA_VER.so after build"
	[ -f "$WORK/build/src/gallium/targets/dril/libdril_dri.so" ] \
		|| die "no libdril_dri.so (swrast_dri.so) after build"
}

# ---- stage: install -----------------------------------------------------------
do_install() {
	need_toolchain
	[ -f "$WORK/build/build.ninja" ] || die "not built -- run stage build first"
	mkdir -p "$SYSROOT"
	DESTDIR="$SYSROOT" meson install -C "$WORK/build" --no-rebuild \
		> "$WORK/install.log" 2>&1 \
		|| { tail -n 30 "$WORK/install.log" >&2; die "install failed"; }
	say install "$D -> $SYSROOT"
}

# ---- stage: verify ------------------------------------------------------------
do_verify() {
	need_toolchain
	for h in GL/gl.h GL/glx.h GL/glext.h GL/glxext.h GL/internal/dri_interface.h; do
		[ -f "$SYSROOT/usr/include/$h" ] || die "verify: missing include/$h"
	done
	for so in libGL.so.1.2.0 libglapi.so.0.0.0 libgallium-$MESA_VER.so; do
		[ -f "$SYSROOT/usr/lib/$so" ] || die "verify: missing lib/$so"
	done
	[ -e "$SYSROOT/usr/lib/libGL.so.1" ] || die "verify: libGL.so.1 symlink missing"
	v=$(pkg-config --modversion gl) || die "verify: pkg-config cannot find gl"
	[ "$v" = "$MESA_VER" ] || die "verify: gl.pc says $v, expected $MESA_VER"
	nm=$PREFIX/bin/$TARGET-nm
	[ -x "$nm" ] || nm=nm
	"$nm" -D --defined-only "$SYSROOT/usr/lib/libGL.so.1.2.0" 2>/dev/null \
		| grep -q ' glXCreateContext$' || die "verify: libGL.so exports no glXCreateContext"
	"$nm" -D --defined-only "$SYSROOT/usr/lib/libGL.so.1.2.0" 2>/dev/null \
		| grep -q ' glBegin$' || die "verify: libGL.so exports no glBegin"
	readelf -d "$SYSROOT/usr/lib/libGL.so.1.2.0" 2>/dev/null \
		| grep -q "libgallium-$MESA_VER.so" \
		|| die "verify: libGL.so does not link libgallium-$MESA_VER.so (direct GLX missing)"
	readelf -d "$SYSROOT/usr/lib/libgallium-$MESA_VER.so" 2>/dev/null \
		| grep -q 'libglapi.so.0' \
		|| die "verify: libgallium does not link libglapi.so.0"
	[ -f "$SYSROOT/usr/lib/dri/swrast_dri.so" ] || die "verify: missing lib/dri/swrast_dri.so"
	"$nm" -D --defined-only "$SYSROOT/usr/lib/dri/swrast_dri.so" 2>/dev/null \
		| grep -q ' __driDriverGetExtensions_swrast$' \
		|| die "verify: swrast_dri.so exports no __driDriverGetExtensions_swrast"
	say verify "swrast_dri.so, libGL.so.1 + libgallium-$MESA_VER.so + libglapi.so.0, gl.pc $v"
}

case "$STAGE" in
	all)     do_fetch; do_deps; do_setup; do_build; do_install; do_verify ;;
	fetch)   do_fetch ;;
	deps)    do_deps ;;
	setup)   do_setup ;;
	build)   do_build ;;
	install) do_install ;;
	verify)  do_verify ;;
	*) echo "unknown stage: $STAGE (try: list)" >&2; exit 2 ;;
esac
