#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# The client-side core of the Xorg port (docs/XORG.md 3.3, "libX11 is on the
# path"): what libxkbfile, xkbcomp and xinit configure against.
#
#   libpthread-stubs 0.5     pthread-stubs.pc only (no code); libxcb requires it
#   libXau           1.0.11  X authority files
#   xcb-proto        1.17.0  protocol descriptions + the python generator (data)
#   libxcb           1.17.0  the X protocol client library
#   libX11           1.8.10  Xlib
#
# Same recipe as ports/xfont: the compiler driver of ports/libdrm
# (prism-cc), STATIC only, --host=x86_64-prismos with config.sub taught the
# triplet, installed with --prefix=/usr into build/xorg-native/sysroot.
# Two packages are architecture-independent and built with the host's own
# tools, without --host (like util-macros in ports/xorg): libpthread-stubs
# and xcb-proto.  Nothing goes into the image: stage `test` builds
# build/xcore-out/xcoretest for you to copy in and run under QEMU.
#
# Cross-build points worth knowing:
#   xcb-proto   libxcb's configure runs the HOST python against xcb-proto's
#               generator and reads `pythondir` / `xcbincludedir` from
#               xcb-proto.pc.  pkg-config does not rebase variables on
#               PKG_CONFIG_SYSROOT_DIR, so after the install the .pc's
#               `prefix=` is rewritten to the sysroot (the file is build-time
#               data of this sysroot, never shipped).
#   libX11      builds a native `makekeys` (CC_FOR_BUILD = the host cc) and
#               reads X11/keysymdef.h: --with-keysymdefdir points at the
#               sysroot's copy, not at whatever the host has installed.
#
# Usage:
#   sh usr/ports/xcore/build.sh               # every stage, in order
#   sh usr/ports/xcore/build.sh stage <name>  # one stage
#   sh usr/ports/xcore/build.sh list
#
# Environment / flags: --prefix --src --sysroot --jobs, the *_VER of each
# package, XORG_MIRROR / XORG_MIRROR2 (default xorg.freedesktop.org/releases/
# individual, then www.x.org).  Needs what `make mlibc` needed, plus
# python3, pkg-config, curl, tar (xz), make, a host cc, and `make xorg` first
# (xorgproto, xtrans, util-macros).
set -e

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
PREFIX=$REPO/build/toolchain/usr
SYSROOT_T=$PREFIX/x86_64-prismos
SRC=$REPO/build/xorg-src
SYSROOT=$REPO/build/xorg-native/sysroot
WORK=$REPO/build/xcore-native
OUT=$REPO/build/xcore-out
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8
PTHSTUBS_VER=${PTHSTUBS_VER:-0.5}
LIBXAU_VER=${LIBXAU_VER:-1.0.11}
XCBPROTO_VER=${XCBPROTO_VER:-1.17.0}
LIBXCB_VER=${LIBXCB_VER:-1.17.0}
LIBX11_VER=${LIBX11_VER:-1.8.10}
XORG_MIRROR=${XORG_MIRROR:-https://xorg.freedesktop.org/releases/individual}
XORG_MIRROR2=${XORG_MIRROR2:-https://www.x.org/releases/individual}
TARGET=x86_64-prismos
STAGE=all

while [ $# -gt 0 ]; do
	case "$1" in
	--prefix)  PREFIX=$2; SYSROOT_T=$2/x86_64-prismos; shift 2 ;;
	--src)     SRC=$2; shift 2 ;;
	--sysroot) SYSROOT=$2; shift 2 ;;
	--jobs)    JOBS=$2; shift 2 ;;
	stage)     STAGE=$2; shift 2 ;;
	list)      echo "fetch pthreadstubs xau xcbproto xcb x11 verify test"; exit 0 ;;
	*) echo "usage: $0 [--prefix dir] [--src dir] [--sysroot dir] [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
	esac
done

PORT=$REPO/usr/ports/xcore
CC=$REPO/usr/ports/libdrm/prism-cc
PD=libpthread-stubs-$PTHSTUBS_VER
AD=libXau-$LIBXAU_VER
PRD=xcb-proto-$XCBPROTO_VER
CD=libxcb-$LIBXCB_VER
XD=libX11-$LIBX11_VER
say() { printf '[xcore/%s] %s\n' "$1" "$2"; }
die() { echo "ports/xcore: $*" >&2; exit 1; }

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

find_tar() { # dir ext...
	d=$1; shift
	for ext in "$@"; do
		if [ -f "$d.$ext" ]; then
			echo "$d.$ext"
			return 0
		fi
	done
	return 0
}

need_toolchain() {
	[ -x "$PREFIX/bin/$TARGET-gcc" ] \
		|| die "no toolchain in $PREFIX -- run \`make mlibc\` first"
	[ -f "$SYSROOT_T/usr/lib/libc.a" ] \
		|| die "no libc.a in $SYSROOT_T -- run \`make mlibc\` first"
	[ -x "$CC" ] || die "no $CC (the driver of ports/libdrm)"
	export PRISM_PREFIX=$PREFIX PRISM_PORTSYS=$SYSROOT
	export PATH="$PREFIX/bin:$PATH"
}

cross_pkgconfig() {
	unset PKG_CONFIG_PATH
	export PKG_CONFIG_SYSROOT_DIR=$SYSROOT
	export PKG_CONFIG_LIBDIR=$SYSROOT/usr/share/pkgconfig:$SYSROOT/usr/lib/pkgconfig
}

# config.sub learns the prismos OS word (same sed as ports/userland, anchored
# on `serenity*`); a config.sub too old for the anchor is replaced by one
# already taught.
teach_triplet() { # dir
	for sub in $(find "$1" -name config.sub); do
		grep -q 'prismos\*' "$sub" && continue
		sed -i 's/| serenity\* /| serenity* | prismos* /' "$sub"
		grep -q 'prismos\*' "$sub" && continue
		good=
		for cand in "$SRC"/libXfont2-*/config.sub "$SRC"/libfontenc-*/config.sub \
			    "$SRC"/libxkbfile-*/config.sub "$SRC"/libXau-*/config.sub; do
			if [ -f "$cand" ] && grep -q 'prismos\*' "$cand"; then
				good=$cand
				break
			fi
		done
		[ -n "$good" ] || die "$sub: no serenity* anchor and no taught config.sub to copy"
		cp "$good" "$sub"
	done
}

# ---- stage: fetch -------------------------------------------------------------
fetch_one() { # dir path-under-mirror
	d=$1; p=$2
	if [ -f "$SRC/$d/configure" ]; then
		return 0
	fi
	f=$(cd "$SRC" && find_tar "$d" tar.xz tar.gz)
	if [ -n "$f" ] && ! tar tf "$SRC/$f" >/dev/null 2>&1; then
		say fetch "$f: not a readable tarball, refetching"
		rm -f "$SRC/$f"
		f=
	fi
	if [ -z "$f" ]; then
		f=$d.tar.xz
		say fetch "$f"
		(cd "$SRC" && fetch_tar "$f" "$XORG_MIRROR/$p/$f" "$XORG_MIRROR2/$p/$f")
	fi
	say fetch "extracting $f"
	(cd "$SRC" && tar xf "$f")
	return 0
}

do_fetch() {
	mkdir -p "$SRC"
	fetch_one "$PD" lib
	fetch_one "$AD" lib
	fetch_one "$PRD" proto
	fetch_one "$CD" lib
	fetch_one "$XD" lib
	for d in "$PD" "$AD" "$PRD" "$CD" "$XD"; do
		[ -f "$SRC/$d/configure" ] || die "$d has no configure -- use a release tarball, not a git checkout"
	done
	for d in "$AD" "$CD" "$XD"; do
		teach_triplet "$SRC/$d"
	done
	for d in "$PD" "$AD" "$PRD" "$CD" "$XD"; do
		f=$(cd "$SRC" && find_tar "$d" tar.xz tar.gz)
		if [ -n "$f" ]; then
			say fetch "$f sha256 $(sha256sum "$SRC/$f" | cut -d' ' -f1)"
		fi
	done
	say fetch "sources ready ($PD $AD $PRD $CD $XD), config.sub taught $TARGET"
}

# ---- autotools helpers --------------------------------------------------------
cfg_has() { # configure flag
	"$1" --help 2>/dev/null | grep -q -e "$2"
}

# flags every X.Org package of this port may or may not know
common_flags() { # configure
	out=
	for fl in --disable-devel-docs --disable-docs --disable-specs \
		  --without-xmlto --without-fop --without-xsltproc \
		  --without-doxygen --without-lint --without-asciidoc \
		  --disable-selective-werror --disable-build-docs; do
		if cfg_has "$1" "$fl"; then
			out="$out $fl"
		fi
	done
	echo "$out"
}

# native_pkg name srcdir -- architecture-independent data, the host's tools
native_pkg() {
	p=$1; sd=$2
	cross_pkgconfig
	mkdir -p "$WORK" "$SYSROOT"
	rm -rf "$WORK/$p"
	mkdir -p "$WORK/$p"
	cd "$WORK/$p"
	say "$p" "configure (host tools, no --host)"
	# shellcheck disable=SC2046
	"$sd/configure" --prefix=/usr $(common_flags "$sd/configure") \
		> "$WORK/$p-configure.log" 2>&1 \
		|| { tail -n 40 "$WORK/$p-configure.log" >&2; die "$p configure failed (log: $WORK/$p-configure.log)"; }
	make > "$WORK/$p-build.log" 2>&1 \
		|| { tail -n 40 "$WORK/$p-build.log" >&2; die "$p build failed (log: $WORK/$p-build.log)"; }
	make install DESTDIR="$SYSROOT" > "$WORK/$p-install.log" 2>&1 \
		|| { tail -n 30 "$WORK/$p-install.log" >&2; die "$p install failed (log: $WORK/$p-install.log)"; }
	say "$p" "installed into $SYSROOT"
}

# cross_pkg name srcdir [extra configure args...] -- static, --host=x86_64-prismos
cross_pkg() {
	p=$1; sd=$2; shift 2
	need_toolchain
	cross_pkgconfig
	command -v pkg-config >/dev/null || die "no pkg-config on the host"
	mkdir -p "$WORK" "$SYSROOT"
	rm -rf "$WORK/$p"
	mkdir -p "$WORK/$p"
	cd "$WORK/$p"
	extra=$(common_flags "$sd/configure")
	# a cross configure cannot run XORG_CHECK_MALLOC_ZERO's test
	if cfg_has "$sd/configure" "enable-malloc0returnsnull"; then
		extra="$extra --enable-malloc0returnsnull=no"
	fi
	BUILD=$(sh "$REPO/usr/ports/toolchain/guess.sh" "$(for g in "$sd/config.guess" "$sd/build-aux/config.guess"; do [ -f "$g" ] && { echo "$g"; break; }; done)")
	# Teach libtool in configure that prismos* can build shared libraries
	sed -i 's/lt_prog_compiler_can_build_shared=no/lt_prog_compiler_can_build_shared=yes/g; /prismos/!s/linux\*)/linux*|prismos*)/g; /prismos/!s/linux\* |/linux* | prismos* |/g' "$sd/configure"
	say "$p" "configure --host=$TARGET --enable-shared --enable-static"
	# shellcheck disable=SC2086
	env CC="$CC" \
	    AR="$PREFIX/bin/$TARGET-ar" \
	    RANLIB="$PREFIX/bin/$TARGET-ranlib" \
	    NM="$PREFIX/bin/$TARGET-nm" \
	    STRIP="$PREFIX/bin/$TARGET-strip" \
	    CC_FOR_BUILD="${CC_FOR_BUILD:-cc}" \
	    CFLAGS="-O2" \
	    CPPFLAGS="-I$SYSROOT/usr/include" \
	    LDFLAGS="-L$SYSROOT/usr/lib" \
	    PKG_CONFIG=pkg-config \
	    can_build_shared=yes \
	    lt_cv_deplibs_check_method=pass_all \
	"$sd/configure" \
		--build="$BUILD" --host="$TARGET" --prefix=/usr \
		--enable-shared --enable-static --disable-dependency-tracking \
		--disable-nls --disable-rpath \
		$extra "$@" \
		> "$WORK/$p-configure.log" 2>&1 \
		|| { tail -n 40 "$WORK/$p-configure.log" >&2; die "$p configure failed (log: $WORK/$p-configure.log, config.log in $WORK/$p)"; }
	# prism-cc links --whole-archive after the archives, where it does nothing:
	# libX11.so lost what only its libxkb.la, libxcms.la... define (125
	# functions, XkbGetControls among them).  Without the flag libtool
	# unpacks these archives and links their objects.
	sed -i 's/^whole_archive_flag_spec=.*/whole_archive_flag_spec=""/' libtool
	say "$p" "make -j$JOBS"
	make -j"$JOBS" > "$WORK/$p-build.log" 2>&1 \
		|| { tail -n 40 "$WORK/$p-build.log" >&2; die "$p build failed (log: $WORK/$p-build.log)"; }
	make install DESTDIR="$SYSROOT" > "$WORK/$p-install.log" 2>&1 \
		|| { tail -n 30 "$WORK/$p-install.log" >&2; die "$p install failed (log: $WORK/$p-install.log)"; }
	find "$SYSROOT/usr/lib" -name '*.la' -exec rm -f {} + 2>/dev/null || true
	say "$p" "installed into $SYSROOT"
}

# ---- stages -------------------------------------------------------------------
need_proto() {
	for pc in xproto xtrans; do
		[ -f "$SYSROOT/usr/share/pkgconfig/$pc.pc" ] || [ -f "$SYSROOT/usr/lib/pkgconfig/$pc.pc" ] \
			|| die "no $pc.pc in $SYSROOT -- run \`make xorg\` first"
	done
}

do_pthreadstubs() {
	[ -f "$SRC/$PD/configure" ] || die "no $SRC/$PD -- run stage fetch first"
	native_pkg pthread-stubs "$SRC/$PD"
}

do_xau() {
	need_proto
	[ -f "$SRC/$AD/configure" ] || die "no $SRC/$AD -- run stage fetch first"
	cross_pkg libXau "$SRC/$AD"
}

do_xcbproto() {
	[ -f "$SRC/$PRD/configure" ] || die "no $SRC/$PRD -- run stage fetch first"
	command -v python3 >/dev/null || die "xcb-proto and libxcb need python3 on the host"
	native_pkg xcb-proto "$SRC/$PRD"
    # xcb-proto >= 1.16 writes ${pc_sysrootdir} into xcbincludedir / pythondir
    # itself, so pkg-config (PKG_CONFIG_SYSROOT_DIR is set) rebases them: the
    # prefix must stay /usr.  Older releases have no such variable and need the
    # prefix made absolute.
    pc=$SYSROOT/usr/share/pkgconfig/xcb-proto.pc
    [ -f "$pc" ] || pc=$SYSROOT/usr/lib/pkgconfig/xcb-proto.pc
    [ -f "$pc" ] || die "xcb-proto.pc was not installed"
    if grep -q 'pc_sysrootdir' "$pc"; then
        sed -i "s|^prefix=.*|prefix=/usr|" "$pc"
    else
        sed -i "s|^prefix=.*|prefix=$SYSROOT/usr|" "$pc"
    fi
	[ -n "$(find "$SYSROOT/usr" -type d -name xcbgen | head -n 1)" ] \
		|| die "xcb-proto installed no xcbgen python module under $SYSROOT/usr"
	say xcb-proto "xcb-proto.pc now points at the sysroot"
}

do_xcb() {
	for l in libXau.a; do
		[ -f "$SYSROOT/usr/lib/$l" ] || die "libxcb needs $l -- run stage xau first"
	done
	for pc in pthread-stubs xcb-proto; do
		[ -f "$SYSROOT/usr/share/pkgconfig/$pc.pc" ] || [ -f "$SYSROOT/usr/lib/pkgconfig/$pc.pc" ] \
			|| die "libxcb needs $pc.pc -- run stages pthreadstubs and xcbproto first"
	done
	command -v python3 >/dev/null || die "libxcb needs python3 on the host"
	[ -f "$SRC/$CD/configure" ] || die "no $SRC/$CD -- run stage fetch first"
	# the generator runs on the host
	PYTHON=$(command -v python3) cross_pkg libxcb "$SRC/$CD"
}

do_x11() {
	for l in libxcb.a libXau.a; do
		[ -f "$SYSROOT/usr/lib/$l" ] || die "libX11 needs $l -- run the earlier stages first"
	done
	command -v cc >/dev/null || die "libX11 builds makekeys with the host cc (CC_FOR_BUILD), and there is none"
	[ -f "$SRC/$XD/configure" ] || die "no $SRC/$XD -- run stage fetch first"
	kd=
	if cfg_has "$SRC/$XD/configure" "with-keysymdefdir"; then
		kd="--with-keysymdefdir=$SYSROOT/usr/include/X11"
	fi
	[ -f "$SYSROOT/usr/include/X11/keysymdef.h" ] \
		|| die "no X11/keysymdef.h in $SYSROOT -- run \`make xorg\` first (xorgproto)"
	# shellcheck disable=SC2086
	cross_pkg libX11 "$SRC/$XD" --disable-ipv6 $kd
}

# ---- stage: verify ------------------------------------------------------------
do_verify() {
	need_toolchain
	cross_pkgconfig
	command -v pkg-config >/dev/null || die "verify: no pkg-config on the host"
	for h in X11/Xauth.h xcb/xcb.h xcb/xproto.h X11/Xlib.h X11/Xutil.h X11/keysym.h; do
		[ -f "$SYSROOT/usr/include/$h" ] || die "verify: $SYSROOT/usr/include/$h is missing"
	done
	for l in libXau.a libxcb.a libX11.a; do
		[ -f "$SYSROOT/usr/lib/$l" ] || die "verify: $SYSROOT/usr/lib/$l is missing"
	done
	say verify "headers and the three archives are in the sysroot"
	for pc in "pthread-stubs -" "xau $LIBXAU_VER" "xcb-proto $XCBPROTO_VER" "xcb $LIBXCB_VER" "x11 $LIBX11_VER"; do
		set -- $pc
		v=$(pkg-config --modversion "$1") || die "verify: pkg-config cannot resolve $1 in $SYSROOT"
		if [ "$2" != - ] && [ "$v" != "$2" ]; then
			die "verify: $1.pc says $v, expected $2"
		fi
		say verify "pkg-config $1 $v"
	done
	mkdir -p "$WORK"
	pkg-config --static --libs x11 > "$WORK/x11.libs" 2>/dev/null \
		|| die "verify: pkg-config --static --libs x11 fails (a Requires.private is missing)"
	say verify "x11 static closure: $(cat "$WORK/x11.libs")"

	nm=$PREFIX/bin/$TARGET-nm
	[ -x "$nm" ] || nm=nm
	chk() { # archive symbol...
		a=$1; shift
		"$nm" -g --defined-only "$SYSROOT/usr/lib/$a" 2>/dev/null \
			| awk '$2 ~ /^[TDBR]$/ { print $3 }' | sort -u > "$WORK/defined.txt"
		for s in "$@"; do
			grep -qx "$s" "$WORK/defined.txt" || die "verify: $a does not define $s"
		done
	}
	chk libXau.a XauFileName XauReadAuth XauGetBestAuthByAddr
	chk libxcb.a xcb_connect xcb_disconnect xcb_connection_has_error xcb_get_setup
	chk libX11.a XOpenDisplay XCloseDisplay XStringToKeysym XKeysymToString XDisplayName
	say verify "symbols of libXau, libxcb and libX11 present"
}

# ---- stage: test --------------------------------------------------------------
do_test() {
	need_toolchain
	for l in libX11.a libxcb.a libXau.a; do
		[ -f "$SYSROOT/usr/lib/$l" ] || die "no $l in $SYSROOT -- run the other stages first"
	done
	mkdir -p "$OUT"
	"$CC" -O2 -Wall -I"$SYSROOT/usr/include" \
		-c "$PORT/xcoretest/xcoretest.c" -o "$OUT/xcoretest.o" \
		|| die "xcoretest.c does not compile against the installed headers"
	lm=
	[ -f "$SYSROOT_T/usr/lib/libm.a" ] && lm=-lm
	"$CC" -o "$OUT/xcoretest" "$OUT/xcoretest.o" \
		-L"$SYSROOT/usr/lib" -lX11 -lxcb -lXau $lm \
		|| die "xcoretest does not link against libX11 + libxcb + libXau + libc.a"
	"$PREFIX/bin/$TARGET-strip" "$OUT/xcoretest"
	size=$(wc -c < "$OUT/xcoretest")
	say test "$OUT/xcoretest ($size bytes, static PIE) -- copy it into the image and run it"
}

case "$STAGE" in
	all)          do_fetch; do_pthreadstubs; do_xau; do_xcbproto; do_xcb; do_x11; do_verify; do_test ;;
	fetch)        do_fetch ;;
	pthreadstubs) do_pthreadstubs ;;
	xau)          do_xau ;;
	xcbproto)     do_xcbproto ;;
	xcb)          do_xcb ;;
	x11)          do_x11 ;;
	verify)       do_verify ;;
	test)         do_test ;;
	*) echo "unknown stage: $STAGE (try: list)" >&2; exit 2 ;;
esac
