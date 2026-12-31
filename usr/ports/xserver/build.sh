#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# The xorg-server port, docs/XORG.md section 3, step 5 -- milestone M4:
# `Xorg :0` starts and shows a gray background (modesetting + shadow fb).
# xorg-server 21.1.12, meson cross build for x86_64-prismos.
#
#   patches/xorg-server-21.1.12-prismos.patch
#       meson: host_machine.system() == 'prismos' takes the `linux`
#       os-support branch (VT handling lnx_init.c / VTsw_usl.c, lnx_bell.c ...);
#       xf86_OSlib.h: <sys/kd.h> + <sys/vt.h> and HAS_USL_VTS;
#       lnx_video.c: xf86EnableIO() is a no-op (no iopl / ioperm / /proc/ioports
#       on PrismOS, and modesetting never touches an I/O port);
#       xf86AutoConfig.c / xf86Config.c / xf86str.h: the Linux defaults
#       (modesetting as auto-config driver, XKB rules set "evdev");
#       modesetting/driver.c: builds without libpciaccess AND without the
#       platform bus (upstream 21.1.12 fails on `ms_device_match`).
#       gcc defines __prismos__, not __linux__ (same situation as ports/libdrm).
#   prism-dyncc
#       the C compiler of the cross file: prism-cc, except that executables
#       are linked as dynamic PIEs --export-dynamic (the modules are dlopen()ed
#       DSOs that bind against the server).
#
# Needs, in build/xorg-native/sysroot (build the ports in this order):
#   make xorg xfont xkbcvtfile xcore pixman mesa (GLX: gl.pc, dri.pc), and
#   LIBDRM_LIBRARY=both make libdrm    (modesetting_drv.so links libdrm.so.2)
# plus `make openssl` (libcrypto.a, for -Dsha1=libcrypto; the `deps` stage
# copies libcrypto.a, libcrypto.pc and openssl/*.h into the same sysroot).
#
# Result: build/xserver-out/root, the tree to put in the image:
#   usr/bin/Xorg  usr/lib/xorg/modules/{libshadow,libwfb,...}.so (fb is built into Xorg)
#   usr/lib/xorg/modules/drivers/modesetting_drv.so  usr/lib/libdrm.so.2*
#   etc/X11/xorg.conf
# Nothing is installed into the mlibc sysroot or the image by this script.
#
# Usage:
#   sh ports/xserver/build.sh               # every stage, in order
#   sh ports/xserver/build.sh stage <name>  # fetch deps setup build install verify
#   sh ports/xserver/build.sh list
#
# Environment / flags: --prefix --src --sysroot --jobs,
#   XSERVER_VER (21.1.12: the patch is per version), XSERVER_MIRROR,
#   XSERVER_SHA1 (libcrypto).
set -e

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
PREFIX=$REPO/build/toolchain/usr
SRC=$REPO/build/xorg-src
SYSROOT=$REPO/build/xorg-native/sysroot
OUT=$REPO/build/xserver-out
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8
XSERVER_VER=${XSERVER_VER:-21.1.12}
XSERVER_SHA1=${XSERVER_SHA1:-libcrypto}
XSERVER_MIRROR=${XSERVER_MIRROR:-https://xorg.freedesktop.org/releases/individual/xserver}
XSERVER_MIRROR2=${XSERVER_MIRROR2:-https://www.x.org/releases/individual/xserver}
CC_TARGET=${CC_TARGET:-$REPO/usr/ports/xserver/prism-dyncc}
PORT=$REPO/usr/ports/xserver
STAGE=all

while [ $# -gt 0 ]; do
	case "$1" in
	--prefix)  PREFIX=$2; shift 2 ;;
	--src)     SRC=$2; shift 2 ;;
	--sysroot) SYSROOT=$2; shift 2 ;;
	--jobs)    JOBS=$2; shift 2 ;;
	stage)     STAGE=$2; shift 2 ;;
	list)      echo "fetch deps setup build install verify"; exit 0 ;;
	*) echo "usage: $0 [--prefix dir] [--src dir] [--sysroot dir] [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
	esac
done

SYSROOT_T=$PREFIX/x86_64-prismos
D=xorg-server-$XSERVER_VER
WORK=$OUT/obj
ROOT=$OUT/root
say() { printf '[xserver/%s] %s\n' "$1" "$2"; }
die() { echo "ports/xserver: $*" >&2; exit 1; }

need_toolchain() {
	[ -x "$PREFIX/bin/x86_64-prismos-gcc" ] || die "no toolchain in $PREFIX -- run \`make mlibc\` first"
	[ -f "$SYSROOT_T/usr/lib/libc.so" ] || die "no libc.so in $SYSROOT_T -- run \`make mlibc\` first"
	export PRISM_PREFIX=$PREFIX PRISM_PORTSYS=$SYSROOT
	export PATH="$PREFIX/bin:$PATH"
	unset PKG_CONFIG_PATH
	export PKG_CONFIG_SYSROOT_DIR=$SYSROOT
	export PKG_CONFIG_LIBDIR=$SYSROOT/usr/share/pkgconfig:$SYSROOT/usr/lib/pkgconfig
}

fetch_tar() { # file url [url ...]
	f=$1
	shift
	for url in "$@"; do
		for resume in "-C -" "" ""; do
			if curl -sS -fL --retry 3 $resume -o "$f.part" "$url" && tar tf "$f.part" >/dev/null 2>&1; then
				mv "$f.part" "$f"
				return 0
			fi
			rm -f "$f.part"
			sleep 2
		done
	done
	die "$f: the download failed or is not a tarball (drop it into $SRC by hand to go offline)"
}

# ---- stage: fetch (+ patch) ---------------------------------------------------
do_fetch() {
	command -v patch >/dev/null || die "no patch on the host"
	mkdir -p "$SRC" "$OUT"
	cd "$SRC"
	f=
	for ext in tar.xz tar.gz; do
		[ -f "$D.$ext" ] && { f=$D.$ext; break; }
	done
	if [ -z "$f" ] && [ ! -d "$D" ]; then
		f=$D.tar.xz
		say fetch "$f"
		fetch_tar "$f" "$XSERVER_MIRROR/$f" "$XSERVER_MIRROR2/$f"
	fi
	if [ ! -d "$D" ]; then
		say fetch "extracting $f"
		tar xf "$f"
	fi
	p=$PORT/patches/xorg-server-$XSERVER_VER-prismos.patch
	[ -f "$p" ] || die "no $p (the patch is per version: XSERVER_VER=$XSERVER_VER)"
	# An already-patched tree may still carry an *older* revision of the
	# patch (a stale build/xorg-src after the patch gained a hunk, e.g.
	# the ms_pci_probe stub).  The marker in the tree tells the two apart:
	# without it, put the patched file back to pristine from the tarball
	# and re-apply, so the fix is never silently skipped.
	if grep -q __prismos__ "$D/hw/xfree86/os-support/xf86_OSlib.h"; then
		if ! grep -q 'define ms_pci_probe NULL' \
				"$D/hw/xfree86/drivers/modesetting/driver.c" \
		   || ! grep -q 'it includes <pciaccess.h>' \
				"$D/hw/xfree86/drivers/modesetting/driver.c" \
		   || ! grep -q 'PrismOS: no PCI bus' "$D/hw/xfree86/common/xf86Bus.c" \
		   || ! grep -q glx_gl_dep "$D/hw/xfree86/dixmods/meson.build"; then
			# the patch touches several files: a partial reset would make
			# `patch` fail on the hunks already applied, so start over from
			# the tarball (the tree has no local changes: it is generated)
			say patch "$D: stale patch revision -- re-extracting and re-applying"
			[ -n "$f" ] || f=$(ls "$D".tar.xz "$D".tar.gz 2>/dev/null | head -n 1)
			[ -n "$f" ] || die "stale $SRC/$D and no tarball to rebuild it from: rm -rf $SRC/$D and run stage fetch"
			rm -rf "$D"
			tar xf "$f"
			( cd "$D" && patch -p1 < "$p" >"$WORK.patch.log" 2>&1 ) \
				|| { cat "$WORK.patch.log" >&2; die "the patch does not apply to $D"; }
		else
			say patch "$D already patched"
		fi
	else
		( cd "$D" && patch -p1 < "$p" >"$WORK.patch.log" 2>&1 ) \
			|| { cat "$WORK.patch.log" >&2; die "the patch does not apply to $D"; }
		say patch "applied $(basename "$p")"
	fi
}

# ---- stage: deps --------------------------------------------------------------
# libcrypto for -Dsha1=libcrypto: the openssl port keeps its own sysroot;
# the files meson needs are copied into the shared one, because the cross
# pkg-config has a single PKG_CONFIG_SYSROOT_DIR.
do_deps() {
	if [ "$XSERVER_SHA1" = libcrypto ]; then
		o=$REPO/build/openssl-out/sysroot/usr
		[ -f "$o/lib/libcrypto.a" ] || die "no $o/lib/libcrypto.a -- run \`make openssl\` first"
		mkdir -p "$SYSROOT/usr/lib/pkgconfig" "$SYSROOT/usr/include"
		cp "$o/lib/libcrypto.a" "$SYSROOT/usr/lib/"
		cp "$o/lib/pkgconfig/libcrypto.pc" "$SYSROOT/usr/lib/pkgconfig/"
		rm -rf "$SYSROOT/usr/include/openssl"
		cp -r "$o/include/openssl" "$SYSROOT/usr/include/"
	fi
	need_toolchain
	for m in xproto xextproto randrproto kbproto inputproto xtrans pixman-1 xfont2 xkbfile libdrm glproto gl dri; do
		pkg-config --exists "$m" || die "pkg-config cannot find '$m' in $SYSROOT (see the header of this script for the order of the ports)"
	done
	[ -f "$SYSROOT/usr/lib/libdrm.so" ] || [ -f "$SYSROOT/usr/lib/libdrm.so.2" ] \
		|| die "no libdrm.so in $SYSROOT/usr/lib -- run \`LIBDRM_LIBRARY=both make libdrm\`"
	say deps "all the libraries are in $SYSROOT"
}

# ---- stage: setup -------------------------------------------------------------
do_setup() {
	need_toolchain
	command -v meson >/dev/null || die "no meson on the host (>= 0.58)"
	command -v ninja >/dev/null || die "no ninja on the host"
	[ -f "$SRC/$D/meson.build" ] || die "no $SRC/$D -- run stage fetch first"
	grep -q __prismos__ "$SRC/$D/hw/xfree86/os-support/xf86_OSlib.h" || die "$D is not patched -- run stage fetch first"
	mkdir -p "$WORK"
	nm=$PREFIX/bin/x86_64-prismos-nm
	{
		echo "[binaries]"
		echo "c = '$CC_TARGET'"
		echo "ar = '$PREFIX/bin/x86_64-prismos-ar'"
		echo "ranlib = '$PREFIX/bin/x86_64-prismos-ranlib'"
		echo "strip = '$PREFIX/bin/x86_64-prismos-strip'"
		[ -x "$nm" ] && echo "nm = '$nm'"
		echo "pkg-config = ['pkg-config', '--static']"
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

	# options the version does not know are skipped, not handed to meson
	opts=
	for kv in udev=false udev_kms=false glamor=false dri1=false dri2=false dri3=false \
		  glx=true secure-rpc=false systemd_logind=false xorg=true xephyr=false \
		  xnest=false xvfb=false xwayland=false xdmcp=false xdm-auth-1=false \
		  pciaccess=false int10=false vgahw=false agp=false dpms=true \
		  suid_wrapper=false docs=false devel-docs=false sha1=$XSERVER_SHA1 \
		  fallback_input_driver=evdev \
		  xkb_dir=/usr/share/X11/xkb xkb_output_dir=/var/lib/xkb \
		  log_dir=/var/log default_font_path=built-ins; do
		k=${kv%%=*}
		if grep -q "^option('$k'" "$SRC/$D/meson_options.txt"; then
			opts="$opts -D$kv"
		else
			say setup "option '$k' is not in $D -- skipped"
		fi
	done
	say setup "meson setup (cross, prefix /usr, sha1=$XSERVER_SHA1)"
	rm -rf "$WORK/build"
	# shellcheck disable=SC2086
	meson setup "$WORK/build" "$SRC/$D" --cross-file "$WORK/cross.txt" \
		--prefix=/usr --libdir=lib --buildtype=release -Db_lundef=false \
		"-Dc_link_args=-L$SYSROOT/usr/lib" $opts \
		> "$WORK/setup.log" 2>&1 \
		|| { tail -n 40 "$WORK/setup.log" >&2; die "meson setup failed (log: $WORK/setup.log)"; }
	say setup "configured (log: $WORK/setup.log)"
}

do_build() {
	need_toolchain
	[ -f "$WORK/build/build.ninja" ] || die "not configured -- run stage setup first"
	say build "ninja -j$JOBS"
	ninja -C "$WORK/build" -j"$JOBS" > "$WORK/build.log" 2>&1 \
		|| { tail -n 40 "$WORK/build.log" >&2; die "build failed (log: $WORK/build.log)"; }
	[ -f "$WORK/build/hw/xfree86/Xorg" ] || die "no Xorg in $WORK/build/hw/xfree86 after the build"
}

# ---- stage: install -----------------------------------------------------------
# A DESTDIR tree for the image: the server, its modules, libdrm.so.2 (the one
# runtime dependency of modesetting_drv.so) and xorg.conf.
do_install() {
	need_toolchain
	[ -f "$WORK/build/hw/xfree86/Xorg" ] || die "not built -- run stage build first"
	rm -rf "$ROOT"
	mkdir -p "$ROOT"
	DESTDIR="$ROOT" meson install -C "$WORK/build" --no-rebuild >"$WORK/install.log" 2>&1 \
		|| { tail -n 30 "$WORK/install.log" >&2; die "install failed (log: $WORK/install.log)"; }
	# build-time only: headers, pkg-config files, the SDK
	rm -rf "$ROOT/usr/include" "$ROOT/usr/lib/pkgconfig" "$ROOT/usr/share/pkgconfig" \
	       "$ROOT/usr/lib/xorg/Xorg.wrap" "$ROOT/usr/share/man"
	mkdir -p "$ROOT/usr/lib" "$ROOT/etc/X11" "$ROOT/var/log" "$ROOT/var/lib/xkb"
	for f in "$SYSROOT"/usr/lib/libdrm.so.2*; do
		[ -f "$f" ] && cp -a "$f" "$ROOT/usr/lib/"
	done
	cp "$PORT/conf/xorg.conf" "$ROOT/etc/X11/xorg.conf"
	say install "$ROOT"
}

# ---- stage: verify ------------------------------------------------------------
do_verify() {
	export LC_ALL=C
	re=$PREFIX/bin/x86_64-prismos-readelf
	[ -x "$re" ] || die "no $re"
	X=$ROOT/usr/bin/Xorg
	M=$ROOT/usr/lib/xorg/modules
	fail=0
	need() { # description command...
		d=$1; shift
		"$@" >/dev/null 2>&1 || { say verify "FAIL: $d"; fail=1; }
	}
	[ -f "$X" ] || die "no $X -- run stage install first"
	hdr=$("$re" -lW "$X"); dyn=$("$re" -dW "$X")
	need "Xorg has PT_INTERP /lib/ld.so" sh -c "echo \"\$1\" | grep -q 'program interpreter: /lib/ld.so'" _ "$hdr"
	need "Xorg needs libc.so" sh -c "echo \"\$1\" | grep -q 'NEEDED.*libc.so'" _ "$dyn"
	need "Xorg is position independent" sh -c "$re -hW \"$X\" | grep -q 'DYN'"
	need "Xorg exports xf86LoadSubModule (--export-dynamic)" sh -c "$re --dyn-syms -W \"$X\" | grep -q ' xf86LoadSubModule\$'"
	for m in drivers/modesetting_drv.so libshadow.so extensions/libglx.so; do
		need "$m is installed" test -f "$M/$m"
		if [ -f "$M/$m" ]; then
			need "$m has no text relocations" sh -c "! $re -dW \"$M/$m\" | grep -q TEXTREL"
			need "$m exports its ModuleData" sh -c "$re --dyn-syms -W \"$M/$m\" | grep -q 'ModuleData\$'"
		fi
	done
	need "Xorg exports fbScreenInit (fb is built in, there is no libfb.so)" sh -c "$re --dyn-syms -W \"$X\" | grep -q ' fbScreenInit\$'"
	need "libglx.so needs libGL.so.1" sh -c "$re -dW \"$M/extensions/libglx.so\" | grep -q 'NEEDED.*libGL.so.1'"
	need "modesetting_drv.so needs libdrm.so.2" sh -c "$re -dW \"$M/drivers/modesetting_drv.so\" | grep -q 'NEEDED.*libdrm.so.2'"
	need "libdrm.so.2 is in the tree" sh -c "ls \"$ROOT\"/usr/lib/libdrm.so.2* >/dev/null"
	need "xorg.conf is in the tree" test -f "$ROOT/etc/X11/xorg.conf"
	[ "$fail" -eq 0 ] || die "verify failed"
	say verify "Xorg, modesetting_drv.so, libshadow.so, libglx.so and xorg.conf are in $ROOT"
}

case "$STAGE" in
	all)   do_fetch; do_deps; do_setup; do_build; do_install; do_verify ;;
	fetch) do_fetch ;;
	deps)  do_deps ;;
	setup) do_setup ;;
	build) do_build ;;
	install) do_install ;;
	verify) do_verify ;;
	*) echo "unknown stage: $STAGE (try: list)" >&2; exit 2 ;;
esac