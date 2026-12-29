#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# Section 3.3 step 2 of Xorg roadmap: libxcvt (Meson cross build) and
# libxkbfile (autotools cross build against xorgproto + mlibc sysroot).
# Both install into build/xorg-native/sysroot (--prefix=/usr), static, through
# the same compiler driver as ports/libdrm, ports/pixman and ports/xfont
# (ports/libdrm/prism-cc, which is NOT in PATH: this script points at it and
# exports what it reads).
#
# NOTE: libxkbfile's pkg-config file requires x11 (libX11): its configure
# stops with "Package x11 was not found" until libXau, libxcb and libX11 are
# in the sysroot.  Build those first (docs/XORG.md, 3.3), or run
# `stage xcvt` alone now.
#
# Usage:
#   sh ports/xkbcvtfile/build.sh               # every stage, in order
#   sh ports/xkbcvtfile/build.sh stage <name>  # one stage
#   sh ports/xkbcvtfile/build.sh list
set -e

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
PREFIX=$REPO/build/toolchain/usr
SYSROOT_T=$PREFIX/x86_64-prismos
SRC=$REPO/build/xorg-src
SYSROOT=$REPO/build/xorg-native/sysroot
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8

LIBXCVT_VER=${LIBXCVT_VER:-0.1.3}
LIBXKBFILE_VER=${LIBXKBFILE_VER:-1.1.3}
XORG_MIRROR=${XORG_MIRROR:-https://xorg.freedesktop.org/releases/individual}
XORG_MIRROR2=${XORG_MIRROR2:-https://www.x.org/releases/individual}
TARGET_TRIPLET=${TARGET_TRIPLET:-x86_64-prismos}
CC_TARGET=${CC_TARGET:-$REPO/usr/ports/libdrm/prism-cc}
STAGE=all

while [ $# -gt 0 ]; do
	case "$1" in
	--prefix)  PREFIX=$2; SYSROOT_T=$2/x86_64-prismos; shift 2 ;;
	--src)     SRC=$2; shift 2 ;;
	--sysroot) SYSROOT=$2; shift 2 ;;
	--jobs)    JOBS=$2; shift 2 ;;
	stage)     STAGE=$2; shift 2 ;;
	list)      echo "fetch xcvt xkbfile verify"; exit 0 ;;
	*) echo "usage: $0 [--prefix dir] [--src dir] [--sysroot dir] [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
	esac
done

WORK=$(dirname "$SYSROOT")/obj
say() { printf '[xkbcvtfile/%s] %s\n' "$1" "$2"; }
die() { echo "ports/xkbcvtfile: $*" >&2; exit 1; }

# The driver reads PRISM_PREFIX / PRISM_PORTSYS; the cross tools
# (x86_64-prismos-ar ...) are looked up in PATH.
need_toolchain() {
	[ -x "$PREFIX/bin/${TARGET_TRIPLET}-gcc" ] \
		|| die "no toolchain in $PREFIX -- run \`make mlibc\` first"
	[ -f "$SYSROOT_T/usr/lib/libc.a" ] \
		|| die "no libc.a in $SYSROOT_T -- run \`make mlibc\` first"
	[ -x "$CC_TARGET" ] || die "no $CC_TARGET (the driver of ports/libdrm)"
	export PRISM_PREFIX=$PREFIX PRISM_PORTSYS=$SYSROOT
	export PATH="$PREFIX/bin:$PATH"
}

cross_pkgconfig() {
	unset PKG_CONFIG_PATH
	export PKG_CONFIG_SYSROOT_DIR=$SYSROOT
	export PKG_CONFIG_LIBDIR=$SYSROOT/usr/share/pkgconfig:$SYSROOT/usr/lib/pkgconfig
}

fetch_tar() {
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
	die "$f: download failed or not a valid archive (drop into $SRC for offline build)"
}

# config.sub learns the prismos OS word (same sed as ports/userland and
# ports/xfont, anchored on `serenity*`).
teach_triplet() { # dir
	for sub in $(find "$1" -name config.sub); do
		grep -q 'prismos\*' "$sub" && continue
		sed -i 's/| serenity\* /| serenity* | prismos* /' "$sub"
		grep -q 'prismos\*' "$sub" && continue
		good=
		for cand in "$SRC"/libXfont2-*/config.sub "$SRC"/libfontenc-*/config.sub; do
			if [ -f "$cand" ] && grep -q 'prismos\*' "$cand"; then
				good=$cand
				break
			fi
		done
		[ -n "$good" ] || die "$sub: no serenity* anchor and no taught config.sub to copy"
		cp "$good" "$sub"
	done
}

fetch_pkg() {
	path=$1; d=${path##*/}
	mkdir -p "$SRC"
	cd "$SRC"
	if [ -f "$d/meson.build" ] || [ -f "$d/configure" ]; then
		return 0
	fi
	f=
	for ext in tar.xz tar.gz; do
		if [ -f "$d.$ext" ]; then
			f=$d.$ext
			break
		fi
	done
	if [ -n "$f" ] && [ ! -d "$d" ] && ! tar tf "$f" >/dev/null 2>&1; then
		say fetch "$f: unreadable archive, refetching"
		rm -f "$f"
		f=
	fi
	if [ -z "$f" ]; then
		f=$d.tar.xz
		say fetch "$f"
		fetch_tar "$f" "$XORG_MIRROR/$path.tar.xz" "$XORG_MIRROR2/$path.tar.xz"
	fi
	if [ ! -d "$d" ]; then
		say fetch "extracting $f"
		tar xf "$f"
	fi
	return 0
}

do_fetch() {
	fetch_pkg "lib/libxcvt-$LIBXCVT_VER"
	fetch_pkg "lib/libxkbfile-$LIBXKBFILE_VER"
	teach_triplet "$SRC/libxkbfile-$LIBXKBFILE_VER"
	say fetch "sources ready (libxcvt-$LIBXCVT_VER, libxkbfile-$LIBXKBFILE_VER), config.sub taught $TARGET_TRIPLET"
}

# the meson cross file: the driver as C compiler, the cross binutils, the
# sysroot's pkg-config files only.  (meson's key is `pkg-config`.)
write_cross_file() {
	cf=$1
	nm=$PREFIX/bin/${TARGET_TRIPLET}-nm
	{
		echo "[binaries]"
		echo "c = '$CC_TARGET'"
		echo "ar = '$PREFIX/bin/${TARGET_TRIPLET}-ar'"
		echo "ranlib = '$PREFIX/bin/${TARGET_TRIPLET}-ranlib'"
		echo "strip = '$PREFIX/bin/${TARGET_TRIPLET}-strip'"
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
		echo "sys_root = '$SYSROOT'"
		echo "pkg_config_libdir = ['$SYSROOT/usr/lib/pkgconfig', '$SYSROOT/usr/share/pkgconfig']"
	} > "$cf"
}

do_xcvt() {
	name="libxcvt-$LIBXCVT_VER"
	need_toolchain
	fetch_pkg "lib/$name"
	[ -f "$SRC/$name/meson.build" ] || die "missing $SRC/$name/meson.build"
	command -v meson >/dev/null || die "meson not found on host"
	command -v ninja >/dev/null || die "ninja not found on host"

	# libxcvt's meson.build declares its library with shared_library(), so
	# -Ddefault_library=static changes nothing: only libxcvt.so is built, the
	# `cvt` tool links it (the static driver ignores .so) and the server
	# would find no libxcvt.a.  library() honours default_library.  Idempotent.
	find "$SRC/$name" -name meson.build -exec sed -i 's/shared_library[[:space:]]*(/library(/g' {} +

	rm -rf "$WORK/$name"
	mkdir -p "$WORK/$name" "$SYSROOT"
	write_cross_file "$WORK/$name/prismos-cross.ini"
	cross_pkgconfig

	sed -i "s/^subdir('cvt')/# subdir('cvt')/" "$SRC/$name/meson.build" 2>/dev/null || true
	meson setup "$WORK/$name/build" "$SRC/$name" \
		--cross-file "$WORK/$name/prismos-cross.ini" \
		--prefix=/usr --libdir=lib --buildtype=release \
		-Ddefault_library=both -Db_lundef=false \
		>"$WORK/$name/meson.log" 2>&1 \
		|| { tail -n 25 "$WORK/$name/meson.log" >&2; die "$name: meson setup failed (log: $WORK/$name/meson.log; $WORK/$name/build/meson-logs/meson-log.txt)"; }

	ninja -C "$WORK/$name/build" -j"$JOBS" >"$WORK/$name/ninja.log" 2>&1 \
		|| { tail -n 25 "$WORK/$name/ninja.log" >&2; die "$name: ninja build failed"; }

	DESTDIR="$SYSROOT" meson install -C "$WORK/$name/build" --no-rebuild \
		>"$WORK/$name/install.log" 2>&1 \
		|| { tail -n 25 "$WORK/$name/install.log" >&2; die "$name: install failed"; }

	[ -f "$SYSROOT/usr/include/libxcvt/libxcvt.h" ] \
		|| die "$name: missing libxcvt/libxcvt.h in $SYSROOT/usr/include"
	[ -f "$SYSROOT/usr/lib/libxcvt.a" ] \
		|| die "$name: no libxcvt.a installed (its meson.build still builds a shared library only -- send me the library line of $SRC/$name/lib/meson.build)"
	say xcvt "$name -> $SYSROOT"
}

# cfg_has configure flag -- true if `configure --help` lists the flag
cfg_has() {
	"$1" --help 2>/dev/null | grep -q -e "$2"
}

do_xkbfile() {
	name="libxkbfile-$LIBXKBFILE_VER"
	need_toolchain
	fetch_pkg "lib/$name"
	[ -f "$SRC/$name/configure" ] || die "missing $SRC/$name/configure"
	command -v pkg-config >/dev/null || die "pkg-config not found on host"
	teach_triplet "$SRC/$name"

	rm -rf "$WORK/$name"
	mkdir -p "$WORK/$name" "$SYSROOT"
	cross_pkgconfig

	sd=$SRC/$name
	extra=
	for fl in --disable-docs --disable-specs --disable-devel-docs \
		  --without-xmlto --without-fop --without-xsltproc \
		  --without-asciidoctor --without-doxygen --without-lint \
		  --disable-selective-werror; do
		if cfg_has "$sd/configure" "$fl"; then
			extra="$extra $fl"
		fi
	done
	# a cross-compiling configure cannot run the malloc(0) test
	if cfg_has "$sd/configure" "enable-malloc0returnsnull"; then
		extra="$extra --enable-malloc0returnsnull=no"
	fi

	BUILD=$(sh "$REPO/usr/ports/toolchain/guess.sh" "$(for g in "$sd/config.guess" "$sd/build-aux/config.guess"; do [ -f "$g" ] && { echo "$g"; break; }; done)")
	sed -i 's/lt_prog_compiler_can_build_shared=no/lt_prog_compiler_can_build_shared=yes/g; /prismos/!s/linux\*)/linux*|prismos*)/g; /prismos/!s/linux\* |/linux* | prismos* |/g' "$sd/configure"
	say xkbfile "configure --host=$TARGET_TRIPLET --enable-shared --enable-static"
	# shellcheck disable=SC2086
	( cd "$WORK/$name" \
		&& env CC="$CC_TARGET" \
			AR="$PREFIX/bin/${TARGET_TRIPLET}-ar" \
			RANLIB="$PREFIX/bin/${TARGET_TRIPLET}-ranlib" \
			NM="$PREFIX/bin/${TARGET_TRIPLET}-nm" \
			STRIP="$PREFIX/bin/${TARGET_TRIPLET}-strip" \
			CFLAGS="-O2" \
			CPPFLAGS="-I$SYSROOT/usr/include" \
			LDFLAGS="-L$SYSROOT/usr/lib" \
			PKG_CONFIG=pkg-config \
		"$sd/configure" \
			--build="$BUILD" --host="$TARGET_TRIPLET" \
			--prefix=/usr \
			--enable-static --enable-shared \
			--disable-dependency-tracking --disable-nls --disable-rpath \
			$extra \
			>configure.log 2>&1 ) \
		|| { tail -n 25 "$WORK/$name/configure.log" >&2
		     die "$name: configure failed (log: $WORK/$name/configure.log).  If it says 'Package x11 was not found': libxkbfile needs libX11 -- build libXau, xcb-proto, libxcb and libX11 first (docs/XORG.md 3.3)"; }

	say xkbfile "make -j$JOBS"
	( cd "$WORK/$name" \
		&& make -j"$JOBS" >make.log 2>&1 \
		&& make DESTDIR="$SYSROOT" install >install.log 2>&1 ) \
		|| { tail -n 25 "$WORK/$name/make.log" "$WORK/$name/install.log" >&2; die "$name: build / install failed"; }
	find "$SYSROOT/usr/lib" -name '*.la' -exec rm -f {} + 2>/dev/null || true

	[ -f "$SYSROOT/usr/include/X11/extensions/XKBfile.h" ] \
		|| die "$name: missing X11/extensions/XKBfile.h in $SYSROOT/usr/include"
	say xkbfile "$name -> $SYSROOT"
}

do_verify() {
	need_toolchain
	[ -f "$SYSROOT/usr/include/libxcvt/libxcvt.h" ] \
		|| die "verify: libxcvt/libxcvt.h missing -- run stage xcvt first"
	[ -f "$SYSROOT/usr/include/X11/extensions/XKBfile.h" ] \
		|| die "verify: X11/extensions/XKBfile.h missing -- run stage xkbfile first"
	command -v pkg-config >/dev/null || die "verify: no pkg-config on host"
	cross_pkgconfig

	for pc in libxcvt xkbfile; do
		v=$(pkg-config --modversion "$pc") \
			|| die "verify: pkg-config cannot resolve '$pc' in $SYSROOT"
		say verify "pkg-config $pc $v"
	done

	nm=$PREFIX/bin/${TARGET_TRIPLET}-nm
	[ -x "$nm" ] || nm=nm
	mkdir -p "$WORK"
	"$nm" -g --defined-only "$SYSROOT/usr/lib/libxcvt.a" 2>/dev/null \
		| awk '$2 ~ /^[TDBR]$/ { print $3 }' > "$WORK/xcvt.defined"
	grep -qx libxcvt_gen_mode_info "$WORK/xcvt.defined" \
		|| die "verify: libxcvt.a does not define libxcvt_gen_mode_info"
	"$nm" -g --defined-only "$SYSROOT/usr/lib/libxkbfile.a" 2>/dev/null \
		| awk '$2 ~ /^[TDBR]$/ { print $3 }' > "$WORK/xkbfile.defined"
	n=$(grep -c '^Xkb' "$WORK/xkbfile.defined" || true)
	[ "$n" -gt 0 ] || die "verify: libxkbfile.a defines no Xkb* entry point"
	say verify "libxcvt.a defines libxcvt_gen_mode_info; libxkbfile.a exports $n Xkb* functions"

	# the headers parse (no call: only the symbols and the headers matter)
	tmp_c="$WORK/verify_xcvt_xkbfile.c"
	tmp_o="$WORK/verify_xcvt_xkbfile.o"
	cat >"$tmp_c" <<'EOF'
#include <stdio.h>
#include <X11/Xlib.h>
#include <X11/XKBlib.h>
#include <X11/extensions/XKBfile.h>

int main(void) { return 0; }
EOF
	"$CC_TARGET" -c "$tmp_c" -o "$tmp_o" \
		-I"$SYSROOT/usr/include" \
		|| die "verify: the driver failed to compile the headers from $SYSROOT"
	say verify "headers compile against $SYSROOT"
}

case "$STAGE" in
	all)     do_fetch; do_xcvt; do_xkbfile; do_verify ;;
	fetch)   do_fetch ;;
	xcvt)    do_xcvt ;;
	xkbfile) do_xkbfile ;;
	verify)  do_verify ;;
	*) echo "unknown stage: $STAGE (try: list)" >&2; exit 2 ;;
esac
