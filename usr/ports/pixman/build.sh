#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# The pixman port, step 3 of docs/XORG.md section 3: pixman 0.44.2
# cross-built for x86_64-prismos.  pixman is the pixel-pushing library
# under the X server's software path (fb, shadow, the render extension,
# the modesetting driver on a shadow framebuffer): xorg-server will not
# configure without pixman-1 >= 0.30.
#
# pixman is meson-based, so this is the same cross build as ports/libdrm
# and it reuses that port's driver, ports/libdrm/prism-cc (the compiler of
# the cross file: x86_64-prismos-gcc compiles but does not link by itself,
# and meson links probes while it configures).  Differences from libdrm:
#
#   no patch    pixman has no OS-specific code on x86: its only Linux
#               branch reads /proc/self/auxv to detect ARM features.  A
#               patches/pixman-<ver>-prismos.patch is applied if one exists,
#               so a gap found by the first real build has a place to go.
#   options     every other architecture's SIMD, OpenMP, libpng, GTK, the
#               demos and the tests are switched off.  The x86 SIMD
#               (mmx, sse2, ssse3) stays on `auto`: the implementation is
#               picked at run time from cpuid, and PIXMAN_SIMD=off turns it
#               off if the first boot shows the kernel disagreeing.  TLS is
#               off by default (the server is single threaded; pixman then
#               keeps its implementation cache in a plain global) -- set
#               PIXMAN_TLS=1 once TLS in static PIE is proven.
#
# An option the version's meson_options.txt does not have is skipped, and
# one that does is given the value its TYPE takes (`disabled` for a feature,
# `false` for a boolean), read from the file, so the list survives pixman
# renaming or retyping an option.
#
# The result is installed with --prefix=/usr into the same sysroot as
# ports/xorg and ports/libdrm (build/xorg-native/sysroot):
# usr/include/pixman-1/{pixman.h,pixman-version.h}, usr/lib/libpixman-1.a
# and pixman-1.pc.  Nothing goes into the image: stage `test` builds
# build/pixman-out/pixmantest, for you to copy in and run under QEMU.
#
# STATIC by default, like libdrm: an archive is what the toolchain's link
# recipe handles with the least risk, and xorg-server links pixman into
# the server.  PIXMAN_LIBRARY=both also builds libpixman-1.so.
#
# Usage:
#   sh ports/pixman/build.sh               # every stage, in order
#   sh ports/pixman/build.sh stage <name>  # one stage
#   sh ports/pixman/build.sh list
#
# Environment / flags:
#   --prefix <dir>    toolchain prefix (default build/toolchain/usr)
#   --src <dir>       sources directory (default build/xorg-src)
#   --sysroot <dir>   install root (default build/xorg-native/sysroot)
#   --jobs <n>        parallel jobs (default nproc, capped at 8)
#   PIXMAN_VER        default 0.44.2
#   PIXMAN_LIBRARY    static (default) | both
#   PIXMAN_SIMD       auto (default) | off   (x86 mmx / sse2 / ssse3)
#   PIXMAN_TLS        0 (default) | 1
#   PIXMAN_MIRROR     default https://www.cairographics.org/releases
#   PIXMAN_MIRROR2    default https://xorg.freedesktop.org/releases/individual/lib
#
# Requirements: whatever `make mlibc` already needed (the toolchain and
# the mlibc sysroot must be there), plus meson >= 0.59 + ninja,
# pkg-config, python3, curl, tar (+ gzip or xz), patch only if a patch
# exists.  A pixman-<ver>.tar.gz (or .tar.xz) already in the sources
# directory is used as it is, so the download can be skipped.
set -e

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
PREFIX=$REPO/build/toolchain/usr
SYSROOT_T=$PREFIX/x86_64-prismos
SRC=$REPO/build/xorg-src
SYSROOT=$REPO/build/xorg-native/sysroot
WORK=$REPO/build/pixman-native
OUT=$REPO/build/pixman-out
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8
PIXMAN_VER=${PIXMAN_VER:-0.44.2}
PIXMAN_LIBRARY=${PIXMAN_LIBRARY:-static}
PIXMAN_SIMD=${PIXMAN_SIMD:-auto}
PIXMAN_TLS=${PIXMAN_TLS:-0}
PIXMAN_MIRROR=${PIXMAN_MIRROR:-https://www.cairographics.org/releases}
PIXMAN_MIRROR2=${PIXMAN_MIRROR2:-https://xorg.freedesktop.org/releases/individual/lib}
STAGE=all

while [ $# -gt 0 ]; do
	case "$1" in
	--prefix)  PREFIX=$2; SYSROOT_T=$2/x86_64-prismos; shift 2 ;;
	--src)     SRC=$2; shift 2 ;;
	--sysroot) SYSROOT=$2; shift 2 ;;
	--jobs)    JOBS=$2; shift 2 ;;
	stage)     STAGE=$2; shift 2 ;;
	list)      echo "fetch setup build install verify test"; exit 0 ;;
	*) echo "usage: $0 [--prefix dir] [--src dir] [--sysroot dir] [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
	esac
done

D=pixman-$PIXMAN_VER
PORT=$REPO/usr/ports/pixman
CC=$REPO/usr/ports/libdrm/prism-cc
say() { printf '[pixman/%s] %s\n' "$1" "$2"; }
die() { echo "ports/pixman: $*" >&2; exit 1; }

case "$PIXMAN_LIBRARY" in
static|both) ;;
*) die "PIXMAN_LIBRARY must be 'static' or 'both', not '$PIXMAN_LIBRARY'" ;;
esac
case "$PIXMAN_SIMD" in
auto|off) ;;
*) die "PIXMAN_SIMD must be 'auto' or 'off', not '$PIXMAN_SIMD'" ;;
esac
case "$PIXMAN_TLS" in
0|1) ;;
*) die "PIXMAN_TLS must be 0 or 1, not '$PIXMAN_TLS'" ;;
esac

# fetch_tar file url [url ...] -- same discipline as ports/libdrm: --fail
# so an HTTP error page is never saved under the tarball's name, `tar tf`
# to reject anything that is not an archive.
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

# opt_type optfile name -- the type ('feature', 'boolean', ...) meson's
# options file gives an option, empty if the option is not there.  The
# file is flattened to one option() call per line first, because pixman
# spreads each call over several lines.
opt_type() {
	tr '\n' ' ' < "$1" | sed 's/option[[:space:]]*(/\
&/g' \
		| sed -n "s/^option[[:space:]]*([[:space:]]*'$2'.*type[[:space:]]*:[[:space:]]*'\\([a-z]*\\)'.*/\\1/p" \
		| head -n 1
}

# The toolchain has to be there first: the driver compiles through
# x86_64-prismos-gcc and links libc.a out of the mlibc sysroot.
need_toolchain() {
	[ -x "$PREFIX/bin/x86_64-prismos-gcc" ] \
		|| die "no toolchain in $PREFIX -- run \`make mlibc\` first"
	[ -f "$SYSROOT_T/usr/lib/libc.a" ] \
		|| die "no libc.a in $SYSROOT_T -- run \`make mlibc\` first"
	[ -x "$CC" ] || die "no $CC (the driver of ports/libdrm)"
	# the driver reads these two
	export PRISM_PREFIX=$PREFIX PRISM_PORTSYS=$SYSROOT
	export PATH="$PREFIX/bin:$PATH"
}

# ---- stage: fetch -------------------------------------------------------------
# The tarball (a .tar.gz or .tar.xz already in the sources directory wins
# over the download), extracted, then the prismos patch if the port has one
# -- idempotent, through a marker file in the tree.
do_fetch() {
	mkdir -p "$SRC"
	cd "$SRC"
	if [ ! -f "$D/meson.build" ]; then
		f=
		for ext in tar.gz tar.xz; do
			[ -f "$D.$ext" ] && { f=$D.$ext; break; }
		done
		if [ -n "$f" ] && ! tar tf "$f" >/dev/null 2>&1; then
			say fetch "$f: not a readable tarball, refetching"
			rm -f "$f"
			f=
		fi
		if [ -z "$f" ]; then
			f=$D.tar.gz
			say fetch "$f"
			fetch_tar "$f" "$PIXMAN_MIRROR/$f" "$PIXMAN_MIRROR2/$f" \
				"$PIXMAN_MIRROR2/$D.tar.xz"
		fi
		say fetch "extracting $f"
		tar xf "$f"
	fi
	[ -f "$D/meson.build" ] || die "$D has no meson.build -- pixman before 0.40 is autotools only, use PIXMAN_VER >= 0.40"
	patch=$PORT/patches/$D-prismos.patch
	if [ -f "$patch" ]; then
		if [ -f "$D/.prismos-patched" ]; then
			say fetch "$D: prismos patch already in place"
		else
			patch -d "$D" -p1 --no-backup-if-mismatch < "$patch" >/dev/null \
				|| die "$D: the prismos patch does not apply"
			: > "$D/.prismos-patched"
			say fetch "$D: prismos patch applied"
		fi
	else
		say fetch "$D: no prismos patch (none needed on x86)"
	fi
	say fetch "sources ready ($D)"
}

# ---- stage: setup -------------------------------------------------------------
# The cross file and `meson setup`.  Option names are looked up in the
# version's options file, and each is given the "off" value of its type.
do_setup() {
	need_toolchain
	command -v meson >/dev/null || die "no meson on the host (pip install meson; >= 0.59)"
	command -v ninja >/dev/null || die "no ninja on the host"
	[ -f "$SRC/$D/meson.build" ] || die "no $SRC/$D -- run stage fetch first"
	mkdir -p "$WORK"

	nm=$PREFIX/bin/x86_64-prismos-nm
	{
		echo "[binaries]"
		echo "c = '$CC'"
		echo "ar = '$PREFIX/bin/x86_64-prismos-ar'"
		echo "ranlib = '$PREFIX/bin/x86_64-prismos-ranlib'"
		echo "strip = '$PREFIX/bin/x86_64-prismos-strip'"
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
		# a cross build must not pick up the build machine's libraries
		echo "pkg_config_libdir = ['$SYSROOT/usr/lib/pkgconfig', '$SYSROOT/usr/share/pkgconfig']"
	} > "$WORK/cross.txt"

	optfile=
	for o in meson.options meson_options.txt; do
		[ -f "$SRC/$D/$o" ] && { optfile=$SRC/$D/$o; break; }
	done
	[ -n "$optfile" ] || die "$D has no meson options file"

	off="loongson-mmi vmx arm-simd neon a64-neon iwmmxt iwmmxt2 mips-dspr2 rvv \
		openmp libpng gtk demos tests timers gnuplot"
	[ "$PIXMAN_SIMD" = off ] && off="$off mmx sse2 ssse3"
	[ "$PIXMAN_TLS" = 0 ] && off="$off tls"
	opts=
	for k in $off; do
		t=$(opt_type "$optfile" "$k")
		case "$t" in
		feature) opts="$opts -D$k=disabled" ;;
		boolean) opts="$opts -D$k=false" ;;
		'')      say setup "option '$k' is not in $D -- skipped" ;;
		*)       say setup "option '$k' has type '$t' -- left alone" ;;
		esac
	done

	say setup "meson setup (cross, prefix /usr, default_library=$PIXMAN_LIBRARY, simd=$PIXMAN_SIMD, tls=$PIXMAN_TLS)"
	rm -rf "$WORK/build"
	# shellcheck disable=SC2086
	meson setup "$WORK/build" "$SRC/$D" --cross-file "$WORK/cross.txt" \
		--prefix=/usr --libdir=lib --buildtype=release \
		-Ddefault_library="$PIXMAN_LIBRARY" -Db_lundef=false $opts \
		> "$WORK/setup.log" 2>&1 \
		|| { tail -n 40 "$WORK/setup.log" >&2; die "meson setup failed (log: $WORK/setup.log; build log: $WORK/build/meson-logs/meson-log.txt)"; }
	say setup "configured (log: $WORK/setup.log)"
}

# ---- stage: build -------------------------------------------------------------
do_build() {
	need_toolchain
	[ -f "$WORK/build/build.ninja" ] || die "not configured -- run stage setup first"
	say build "ninja -j$JOBS"
	ninja -C "$WORK/build" -j"$JOBS" > "$WORK/build.log" 2>&1 \
		|| { tail -n 40 "$WORK/build.log" >&2; die "build failed (log: $WORK/build.log)"; }
	[ -f "$WORK/build/pixman/libpixman-1.a" ] || [ -f "$WORK/build/libpixman-1.a" ] \
		|| die "no libpixman-1.a under $WORK/build after the build"
}

# ---- stage: install -----------------------------------------------------------
do_install() {
	need_toolchain
	[ -f "$WORK/build/build.ninja" ] || die "not built -- run stage build first"
	mkdir -p "$SYSROOT"
	DESTDIR="$SYSROOT" meson install -C "$WORK/build" --no-rebuild \
		> "$WORK/install.log" 2>&1 \
		|| { tail -n 30 "$WORK/install.log" >&2; die "install failed (log: $WORK/install.log)"; }
	say install "$D -> $SYSROOT"
}

# ---- stage: verify ------------------------------------------------------------
# What xorg-server and the test program rely on:
#   - the headers, the archive (and the DSO for PIXMAN_LIBRARY=both) and
#     pixman-1.pc are in the sysroot;
#   - pkg-config, pointed at the sysroot the cross way, resolves pixman-1
#     at the right version (xorg-server wants >= 0.30);
#   - the archive defines the entry points the server's fb / shadow /
#     render code calls.  pixman ships no symbol list, so the list below
#     is the set xorg-server and the demos use.
do_verify() {
	need_toolchain
	for h in pixman-1/pixman.h pixman-1/pixman-version.h; do
		[ -f "$SYSROOT/usr/include/$h" ] || die "verify: $SYSROOT/usr/include/$h is missing -- run stage install"
	done
	lib=$SYSROOT/usr/lib/libpixman-1.a
	[ -f "$lib" ] || die "verify: $lib is missing -- run stage install"
	say verify "headers and libpixman-1.a are in the sysroot"

	command -v pkg-config >/dev/null || die "verify: no pkg-config on the host"
	unset PKG_CONFIG_PATH
	export PKG_CONFIG_SYSROOT_DIR=$SYSROOT
	export PKG_CONFIG_LIBDIR=$SYSROOT/usr/share/pkgconfig:$SYSROOT/usr/lib/pkgconfig
	v=$(pkg-config --modversion pixman-1) || die "verify: pkg-config cannot resolve pixman-1 in $SYSROOT"
	[ "$v" = "$PIXMAN_VER" ] || die "verify: pixman-1.pc says $v, expected $PIXMAN_VER"
	pkg-config --atleast-version=0.30.0 pixman-1 \
		|| die "verify: pixman $v is older than the 0.30 xorg-server needs"
	say verify "pkg-config pixman-1 $v"

	nm=$PREFIX/bin/x86_64-prismos-nm
	[ -x "$nm" ] || nm=nm
	mkdir -p "$WORK"
	"$nm" -g --defined-only "$lib" 2>/dev/null \
		| awk '$2 ~ /^[TDBR]$/ { print $3 }' | sort -u > "$WORK/defined.txt"
	cat > "$WORK/needed.txt" <<-EOF
	pixman_blt
	pixman_composite_glyphs
	pixman_fill
	pixman_glyph_cache_create
	pixman_image_composite
	pixman_image_composite32
	pixman_image_create_bits
	pixman_image_create_solid_fill
	pixman_image_fill_rectangles
	pixman_image_get_data
	pixman_image_get_stride
	pixman_image_ref
	pixman_image_set_clip_region
	pixman_image_set_filter
	pixman_image_set_repeat
	pixman_image_set_transform
	pixman_image_unref
	pixman_region32_contains_point
	pixman_region32_extents
	pixman_region32_fini
	pixman_region32_init
	pixman_region32_init_rect
	pixman_region32_intersect
	pixman_region32_union
	pixman_region_fini
	pixman_region_init
	pixman_region_intersect
	pixman_region_union
	pixman_transform_init_scale
	pixman_version
	pixman_version_string
	EOF
	sort -u "$WORK/needed.txt" > "$WORK/needed.sorted"
	miss=$(comm -13 "$WORK/defined.txt" "$WORK/needed.sorted")
	[ -z "$miss" ] || die "verify: libpixman-1.a lacks symbols: $(echo $miss | tr '\n' ' ')"
	say verify "libpixman-1.a defines all $(wc -l < "$WORK/needed.sorted") symbols xorg-server uses"

	if [ "$PIXMAN_LIBRARY" = both ]; then
		dso=$SYSROOT/usr/lib/libpixman-1.so
		[ -e "$dso" ] || die "verify: $dso is missing (PIXMAN_LIBRARY=both)"
		say verify "libpixman-1.so present"
	fi
}

# ---- stage: test --------------------------------------------------------------
# pixmantest compiled and linked with the driver against the installed
# library: a static PIE, stripped.  Linking it is the closure check --
# every libc symbol pixman uses must be answered by libc.a (pixman needs
# the math functions, which mlibc keeps in libc).  The program is NOT put
# into the image; copy build/pixman-out/pixmantest in and run it under
# QEMU: it prints `pixmantest: N/N checks passed` and exits 0.
do_test() {
	need_toolchain
	[ -f "$SYSROOT/usr/lib/libpixman-1.a" ] || die "no libpixman-1.a in $SYSROOT -- run stage install first"
	mkdir -p "$OUT"
	"$CC" -O2 -Wall -I"$SYSROOT/usr/include/pixman-1" \
		-c "$PORT/pixmantest/pixmantest.c" -o "$OUT/pixmantest.o" \
		|| die "pixmantest.c does not compile against the installed headers"
	lm=
	[ -f "$SYSROOT_T/usr/lib/libm.a" ] && lm=-lm
	"$CC" -o "$OUT/pixmantest" "$OUT/pixmantest.o" \
		-L"$SYSROOT/usr/lib" -lpixman-1 $lm \
		|| die "pixmantest does not link against libpixman-1.a + libc.a"
	"$PREFIX/bin/x86_64-prismos-strip" "$OUT/pixmantest"
	size=$(wc -c < "$OUT/pixmantest")
	# the kernel reads an executable whole, up to 4 MiB
	[ "$size" -lt 4194304 ] || die "pixmantest is $size bytes, over the kernel's 4 MiB whole-file read"
	say test "$OUT/pixmantest ($size bytes, static PIE) -- copy it into the image and run it"
}

case "$STAGE" in
	all)     do_fetch; do_setup; do_build; do_install; do_verify; do_test ;;
	fetch)   do_fetch ;;
	setup)   do_setup ;;
	build)   do_build ;;
	install) do_install ;;
	verify)  do_verify ;;
	test)    do_test ;;
	*) echo "unknown stage: $STAGE (try: list)" >&2; exit 2 ;;
esac
