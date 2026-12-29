#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# The font stack of the Xorg port, step 4 of docs/XORG.md section 3:
#
#   zlib        1.3.1   gzip'd PCF fonts (libfontenc and libXfont2 both link it)
#   freetype    2.13.3  scalable fonts under libXfont2
#   libfontenc  1.1.8   font encodings
#   libXfont2   2.0.7   the font code of the X server (xfont2.pc)
#
# xorg-server's xfree86 DDX does not configure without xfont2 >= 2.0.1,
# and xfont2.pc pulls the other three in.  zlib was not on the roadmap
# until now: nothing in the tree built it (openssh and curl are
# --without-zlib), so it is the first package of this port.
#
# Four packages, three build systems, all cross-built for x86_64-prismos
# through the same compiler driver as ports/libdrm and ports/pixman
# (ports/libdrm/prism-cc), STATIC only -- the server links them in:
#
#   zlib        its own hand-written configure (--static); built in a copy
#               of the tree, the script writes into the source directory
#   freetype    meson, like pixman: the cross file, every optional
#               dependency switched off by looking its type up in the
#               version's meson_options.txt (brotli, bzip2, harfbuzz, png)
#   libfontenc  autotools, like ports/userland: --host=x86_64-prismos,
#   libXfont2   config.sub taught the triplet (same sed as userland's
#               teach_triplet), PKG_CONFIG pointed at the port sysroot.
#               A configure flag is only passed if `configure --help`
#               lists it, so a release that dropped or renamed one does
#               not break the run (the docs / xmlto family, the
#               malloc(0) cross-compile answer).
#
# Everything installs with --prefix=/usr into the shared port sysroot,
# build/xorg-native/sysroot, next to xorgproto / libdrm / pixman.
# Nothing goes into the image: stage `test` builds
# build/xfont-out/xfonttest for you to copy in and run under QEMU.
#
# Usage:
#   sh usr/ports/xfont/build.sh               # every stage, in order
#   sh usr/ports/xfont/build.sh stage <name>  # one stage
#   sh usr/ports/xfont/build.sh list
#
# Environment / flags:
#   --prefix <dir>    toolchain prefix (default build/toolchain/usr)
#   --src <dir>       sources directory (default build/xorg-src)
#   --sysroot <dir>   install root (default build/xorg-native/sysroot)
#   --jobs <n>        parallel jobs (default nproc, capped at 8)
#   ZLIB_VER FREETYPE_VER LIBFONTENC_VER LIBXFONT2_VER
#   XFONT_FT_ZLIB     internal (default: FreeType's own inflate, no pkg-config
#                     lookup of zlib) | system (link the zlib built here)
#   XORG_MIRROR       default https://xorg.freedesktop.org/releases/individual
#   XORG_MIRROR2      default https://www.x.org/releases/individual
#
# Requirements: what `make mlibc` needed, plus meson >= 0.59 + ninja
# (freetype), pkg-config, curl, tar (+ gzip / xz), make, sh.  A tarball
# already in the sources directory is used as it is (offline builds).
#
# Needs the `xorg` stage first (xproto, fontsproto and xtrans, which
# libXfont2 configures against): `make xfont` depends on `make xorg`.
set -e

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
PREFIX=$REPO/build/toolchain/usr
SYSROOT_T=$PREFIX/x86_64-prismos
SRC=$REPO/build/xorg-src
SYSROOT=$REPO/build/xorg-native/sysroot
WORK=$REPO/build/xfont-native
OUT=$REPO/build/xfont-out
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8
ZLIB_VER=${ZLIB_VER:-1.3.1}
FREETYPE_VER=${FREETYPE_VER:-2.13.3}
LIBFONTENC_VER=${LIBFONTENC_VER:-1.1.8}
LIBXFONT2_VER=${LIBXFONT2_VER:-2.0.7}
XFONT_FT_ZLIB=${XFONT_FT_ZLIB:-internal}
XORG_MIRROR=${XORG_MIRROR:-https://xorg.freedesktop.org/releases/individual}
XORG_MIRROR2=${XORG_MIRROR2:-https://www.x.org/releases/individual}
STAGE=all

while [ $# -gt 0 ]; do
	case "$1" in
	--prefix)  PREFIX=$2; SYSROOT_T=$2/x86_64-prismos; shift 2 ;;
	--src)     SRC=$2; shift 2 ;;
	--sysroot) SYSROOT=$2; shift 2 ;;
	--jobs)    JOBS=$2; shift 2 ;;
	stage)     STAGE=$2; shift 2 ;;
	list)      echo "fetch zlib freetype fontenc xfont2 verify test"; exit 0 ;;
	*) echo "usage: $0 [--prefix dir] [--src dir] [--sysroot dir] [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
	esac
done

PORT=$REPO/usr/ports/xfont
CC=$REPO/usr/ports/libdrm/prism-cc
ZD=zlib-$ZLIB_VER
FD=freetype-$FREETYPE_VER
ED=libfontenc-$LIBFONTENC_VER
XD=libXfont2-$LIBXFONT2_VER
say() { printf '[xfont/%s] %s\n' "$1" "$2"; }
die() { echo "ports/xfont: $*" >&2; exit 1; }

case "$XFONT_FT_ZLIB" in
internal|system) ;;
*) die "XFONT_FT_ZLIB must be 'internal' or 'system', not '$XFONT_FT_ZLIB'" ;;
esac

# fetch_tar file url [url ...] -- --fail so an HTTP error page is never
# saved under the tarball's name, `tar tf` to reject anything that is not
# an archive (same discipline as ports/libdrm and ports/pixman).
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

# have_tarball dir ext... -- echoes the tarball of dir already in $SRC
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

# opt_type optfile name -- the type meson's options file gives an option,
# empty if it is not there (flattened to one option() call per line first).
opt_type() {
	tr '\n' ' ' < "$1" | sed 's/option[[:space:]]*(/\
&/g' \
		| sed -n "s/^option[[:space:]]*([[:space:]]*'$2'.*type[[:space:]]*:[[:space:]]*'\\([a-z]*\\)'.*/\\1/p" \
		| head -n 1
}

need_toolchain() {
	[ -x "$PREFIX/bin/x86_64-prismos-gcc" ] \
		|| die "no toolchain in $PREFIX -- run \`make mlibc\` first"
	[ -f "$SYSROOT_T/usr/lib/libc.a" ] \
		|| die "no libc.a in $SYSROOT_T -- run \`make mlibc\` first"
	[ -x "$CC" ] || die "no $CC (the driver of ports/libdrm)"
	export PRISM_PREFIX=$PREFIX PRISM_PORTSYS=$SYSROOT
	export PATH="$PREFIX/bin:$PATH"
}

# The cross pkg-config environment: the sysroot's .pc files only, and the
# -I / -L they print rebased on the sysroot.
cross_pkgconfig() {
	unset PKG_CONFIG_PATH
	export PKG_CONFIG_SYSROOT_DIR=$SYSROOT
	export PKG_CONFIG_LIBDIR=$SYSROOT/usr/lib/pkgconfig:$SYSROOT/usr/share/pkgconfig
}

# teach_triplet dir -- config.sub learns the prismos OS word.  The same
# sed as ports/userland (anchored on `serenity*`, idempotent); a config.sub
# too old to have the anchor is replaced by one already taught.
teach_triplet() { # dir
	for sub in $(find "$1" -name config.sub); do
		grep -q 'prismos\*' "$sub" && continue
		sed -i 's/| serenity\* /| serenity* | prismos* /' "$sub"
		grep -q 'prismos\*' "$sub" && continue
		good=
		for cand in "$SRC"/libfontenc-*/config.sub "$SRC"/libXfont2-*/config.sub \
			    "$SRC"/make-*/build-aux/config.sub; do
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
fetch_one() { # dir ext-list url...    (first url list entry is tried first)
	d=$1; exts=$2; shift 2
	[ -f "$SRC/$d/configure" ] || [ -f "$SRC/$d/meson.build" ] && return 0
	f=$(cd "$SRC" && find_tar "$d" $exts)
	if [ -n "$f" ] && ! tar tf "$SRC/$f" >/dev/null 2>&1; then
		say fetch "$f: not a readable tarball, refetching"
		rm -f "$SRC/$f"
		f=
	fi
	if [ -z "$f" ]; then
		f=${1##*/}
		say fetch "$f"
		(cd "$SRC" && fetch_tar "$f" "$@")
	fi
	say fetch "extracting $f"
	(cd "$SRC" && tar xf "$f")
}

do_fetch() {
	mkdir -p "$SRC"
	fetch_one "$ZD" "tar.gz tar.xz" \
		"https://github.com/madler/zlib/releases/download/v$ZLIB_VER/$ZD.tar.gz" \
		"https://zlib.net/fossils/$ZD.tar.gz" \
		"https://zlib.net/$ZD.tar.gz"
	fetch_one "$FD" "tar.xz tar.gz" \
		"https://download.savannah.gnu.org/releases/freetype/$FD.tar.xz" \
		"https://downloads.sourceforge.net/project/freetype/freetype2/$FREETYPE_VER/$FD.tar.xz"
	fetch_one "$ED" "tar.xz tar.gz" \
		"$XORG_MIRROR/lib/$ED.tar.xz" "$XORG_MIRROR2/lib/$ED.tar.xz" \
		"$XORG_MIRROR/lib/$ED.tar.gz"
	fetch_one "$XD" "tar.xz tar.gz" \
		"$XORG_MIRROR/lib/$XD.tar.xz" "$XORG_MIRROR2/lib/$XD.tar.xz" \
		"$XORG_MIRROR/lib/$XD.tar.gz"
	[ -f "$SRC/$ZD/configure" ] || die "$ZD has no configure"
	[ -f "$SRC/$FD/meson.build" ] || die "$FD has no meson.build (FreeType before 2.10 is autotools only)"
	for d in "$ED" "$XD"; do
		[ -f "$SRC/$d/configure" ] || die "$d has no configure -- use a release tarball, not a git checkout"
		teach_triplet "$SRC/$d"
	done
	for p in "$ZD" "$FD" "$ED" "$XD"; do
		f=$(cd "$SRC" && find_tar "$p" tar.xz tar.gz)
		if [ -n "$f" ]; then
			say fetch "$f sha256 $(sha256sum "$SRC/$f" | cut -d' ' -f1)"
		fi
	done
	say fetch "sources ready ($ZD $FD $ED $XD), config.sub taught x86_64-prismos"
}

# ---- stage: zlib --------------------------------------------------------------
# zlib's configure builds in the source tree, so it works in a copy.  Static
# only (--static); the `make install` of a static-only configure installs
# libz.a, zlib.h, zconf.h and zlib.pc.  The only program its configure ever
# runs is the size_t fallback, which mlibc's headers never reach.
do_zlib() {
	need_toolchain
	[ -f "$SRC/$ZD/configure" ] || die "no $SRC/$ZD -- run stage fetch first"
	rm -rf "$WORK/zlib"
	mkdir -p "$WORK"
	cp -R "$SRC/$ZD" "$WORK/zlib"
	cd "$WORK/zlib"
	say zlib "configure (CC=prism-cc)"
	env CC="$CC" AR="$PREFIX/bin/x86_64-prismos-ar" \
	    RANLIB="$PREFIX/bin/x86_64-prismos-ranlib" \
	    NM="$PREFIX/bin/x86_64-prismos-nm" \
	    CFLAGS="-O2 -fPIC" \
	    ./configure --prefix=/usr --uname=prismos \
		> "$WORK/zlib-configure.log" 2>&1 \
		|| { tail -n 30 "$WORK/zlib-configure.log" >&2; die "zlib configure failed (log: $WORK/zlib-configure.log, configure.log in the tree)"; }
	say zlib "make libz.a libz.so"
	make -j"$JOBS" libz.a libz.so.1.3.1 > "$WORK/zlib-build.log" 2>&1 \
		|| { tail -n 40 "$WORK/zlib-build.log" >&2; die "zlib build failed (log: $WORK/zlib-build.log)"; }
	mkdir -p "$SYSROOT"
	make install DESTDIR="$SYSROOT" > "$WORK/zlib-install.log" 2>&1 \
		|| { tail -n 30 "$WORK/zlib-install.log" >&2; die "zlib install failed (log: $WORK/zlib-install.log)"; }
	say zlib "$ZD -> $SYSROOT"
}

# ---- stage: freetype ----------------------------------------------------------
# meson cross build, same cross file as pixman's plus sys_root (so meson
# hands pkg-config PKG_CONFIG_SYSROOT_DIR when XFONT_FT_ZLIB=system looks
# zlib up).  Every optional dependency off, by type; zlib per
# XFONT_FT_ZLIB; mmap stays on `auto` (meson checks mmap() against mlibc).
do_freetype() {
	need_toolchain
	command -v meson >/dev/null || die "no meson on the host (pip install meson; >= 0.59)"
	command -v ninja >/dev/null || die "no ninja on the host"
	[ -f "$SRC/$FD/meson.build" ] || die "no $SRC/$FD -- run stage fetch first"
	if [ "$XFONT_FT_ZLIB" = system ]; then
		[ -f "$SYSROOT/usr/lib/libz.a" ] || die "XFONT_FT_ZLIB=system needs libz.a -- run stage zlib first"
	fi
	mkdir -p "$WORK"
	cross_pkgconfig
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
		echo "sys_root = '$SYSROOT'"
		echo "pkg_config_libdir = ['$SYSROOT/usr/lib/pkgconfig', '$SYSROOT/usr/share/pkgconfig']"
	} > "$WORK/freetype-cross.txt"

	optfile=
	for o in meson.options meson_options.txt; do
		[ -f "$SRC/$FD/$o" ] && { optfile=$SRC/$FD/$o; break; }
	done
	[ -n "$optfile" ] || die "$FD has no meson options file"
	opts=
	for k in brotli bzip2 harfbuzz png tests; do
		t=$(opt_type "$optfile" "$k")
		case "$t" in
		feature) opts="$opts -D$k=disabled" ;;
		boolean) opts="$opts -D$k=false" ;;
		'')      say freetype "option '$k' is not in $FD -- skipped" ;;
		*)       say freetype "option '$k' has type '$t' -- left alone" ;;
		esac
	done
	t=$(opt_type "$optfile" zlib)
	case "$t" in
	combo|feature) opts="$opts -Dzlib=$XFONT_FT_ZLIB" ;;
	'') say freetype "option 'zlib' is not in $FD -- skipped" ;;
	esac

	say freetype "meson setup (cross, prefix /usr, static, zlib=$XFONT_FT_ZLIB)"
	rm -rf "$WORK/freetype-build"
	# shellcheck disable=SC2086
	meson setup "$WORK/freetype-build" "$SRC/$FD" --cross-file "$WORK/freetype-cross.txt" \
		--prefix=/usr --libdir=lib --buildtype=release \
		-Ddefault_library=both -Db_lundef=false $opts \
		> "$WORK/freetype-setup.log" 2>&1 \
		|| { tail -n 40 "$WORK/freetype-setup.log" >&2; die "freetype meson setup failed (log: $WORK/freetype-setup.log; $WORK/freetype-build/meson-logs/meson-log.txt)"; }
	say freetype "ninja -j$JOBS"
	ninja -C "$WORK/freetype-build" -j"$JOBS" > "$WORK/freetype-build.log" 2>&1 \
		|| { tail -n 40 "$WORK/freetype-build.log" >&2; die "freetype build failed (log: $WORK/freetype-build.log)"; }
	mkdir -p "$SYSROOT"
	DESTDIR="$SYSROOT" meson install -C "$WORK/freetype-build" --no-rebuild \
		> "$WORK/freetype-install.log" 2>&1 \
		|| { tail -n 30 "$WORK/freetype-install.log" >&2; die "freetype install failed (log: $WORK/freetype-install.log)"; }
	say freetype "$FD -> $SYSROOT"
}

# ---- autotools helper ---------------------------------------------------------
# cfg_has configure flag -- true if `configure --help` lists the flag.
cfg_has() { # configure flag
	"$1" --help 2>/dev/null | grep -q -e "$2"
}

# autotools_pkg name srcdir [extra configure args...]
autotools_pkg() {
	p=$1; sd=$2; shift 2
	need_toolchain
	cross_pkgconfig
	[ -f "$sd/configure" ] || die "no $sd/configure -- run stage fetch first"
	command -v pkg-config >/dev/null || die "no pkg-config on the host"
	mkdir -p "$WORK"
	rm -rf "$WORK/$p"
	mkdir -p "$WORK/$p"
	cd "$WORK/$p"

	extra=
	for fl in --disable-devel-docs --disable-docs --disable-specs \
		  --without-xmlto --without-fop --without-xsltproc \
		  --without-doxygen --without-lint --without-asciidoc \
		  --disable-selective-werror; do
		cfg_has "$sd/configure" "$fl" && extra="$extra $fl"
	done
	# A cross-compiling configure cannot run XORG_CHECK_MALLOC_ZERO's test
	# program and stops unless told the answer; mlibc's malloc(0) returns
	# a valid pointer, hence `no`.
	cfg_has "$sd/configure" "enable-malloc0returnsnull" \
		&& extra="$extra --enable-malloc0returnsnull=no"
	# No font server, no network: libXfont2 only needs the local font code.
	for fl in --disable-tcp-transport --disable-ipv6 --disable-local-transport; do
		cfg_has "$sd/configure" "${fl#--disable-}" && extra="$extra $fl"
	done

	sed -i 's/lt_prog_compiler_can_build_shared=no/lt_prog_compiler_can_build_shared=yes/g; /prismos/!s/linux\*)/linux*|prismos*)/g; /prismos/!s/linux\* |/linux* | prismos* |/g' "$sd/configure"
	say "$p" "configure --host=x86_64-prismos --enable-shared --enable-static"
	BUILD=$(sh "$REPO/usr/ports/toolchain/guess.sh" "$(for g in "$sd/config.guess" "$sd/build-aux/config.guess"; do [ -f "$g" ] && { echo "$g"; break; }; done)")
	# shellcheck disable=SC2086
	env CC="$CC" \
	    AR="$PREFIX/bin/x86_64-prismos-ar" \
	    RANLIB="$PREFIX/bin/x86_64-prismos-ranlib" \
	    NM="$PREFIX/bin/x86_64-prismos-nm" \
	    STRIP="$PREFIX/bin/x86_64-prismos-strip" \
	    CFLAGS="-O2 -fPIC" \
	    CPPFLAGS="-I$SYSROOT/usr/include" \
	    LDFLAGS="-L$SYSROOT/usr/lib" \
	    PKG_CONFIG=pkg-config \
	"$sd/configure" \
		--build="$BUILD" --host=x86_64-prismos --prefix=/usr \
		--enable-shared --enable-static --disable-dependency-tracking \
		--disable-nls --disable-rpath \
		$extra "$@" \
		> "$WORK/$p-configure.log" 2>&1 \
		|| { tail -n 40 "$WORK/$p-configure.log" >&2; die "$p configure failed (log: $WORK/$p-configure.log, config.log in $WORK/$p)"; }
	say "$p" "make -j$JOBS"
	make -j"$JOBS" noinst_PROGRAMS= > "$WORK/$p-build.log" 2>&1 \
		|| { tail -n 40 "$WORK/$p-build.log" >&2; die "$p build failed (log: $WORK/$p-build.log)"; }
	mkdir -p "$SYSROOT"
	make install DESTDIR="$SYSROOT" noinst_PROGRAMS= > "$WORK/$p-install.log" 2>&1 \
		|| { tail -n 30 "$WORK/$p-install.log" >&2; die "$p install failed (log: $WORK/$p-install.log)"; }
	# libtool leaves .la files whose paths name the build machine
	find "$SYSROOT/usr/lib" -name '*.la' -exec rm -f {} + 2>/dev/null || true
	say "$p" "installed into $SYSROOT"
}

do_fontenc() {
	[ -f "$SYSROOT/usr/lib/libz.a" ] || die "libfontenc needs zlib -- run stage zlib first"
	autotools_pkg libfontenc "$SRC/$ED"
}

do_xfont2() {
	for l in libz.a libfreetype.a libfontenc.a; do
		[ -f "$SYSROOT/usr/lib/$l" ] || die "libXfont2 needs $l -- run the zlib, freetype and fontenc stages first"
	done
	[ -f "$SYSROOT/usr/share/pkgconfig/fontsproto.pc" ] || [ -f "$SYSROOT/usr/lib/pkgconfig/fontsproto.pc" ] \
		|| die "no fontsproto.pc in $SYSROOT -- run \`make xorg\` first (xorgproto)"
	[ -f "$SYSROOT/usr/lib/pkgconfig/xtrans.pc" ] || [ -f "$SYSROOT/usr/share/pkgconfig/xtrans.pc" ] \
		|| die "no xtrans.pc in $SYSROOT -- run \`make xorg\` first (xtrans)"
	autotools_pkg libXfont2 "$SRC/$XD"
}

# ---- stage: verify ------------------------------------------------------------
do_verify() {
	need_toolchain
	cross_pkgconfig
	command -v pkg-config >/dev/null || die "verify: no pkg-config on the host"
	for h in zlib.h zconf.h freetype2/ft2build.h freetype2/freetype/freetype.h \
		 X11/fonts/fontenc.h X11/fonts/libxfont2.h; do
		[ -f "$SYSROOT/usr/include/$h" ] || die "verify: $SYSROOT/usr/include/$h is missing"
	done
	for l in libz.a libfreetype.a libfontenc.a libXfont2.a; do
		[ -f "$SYSROOT/usr/lib/$l" ] || die "verify: $SYSROOT/usr/lib/$l is missing"
	done
	say verify "headers and the four archives are in the sysroot"

	for pc in "zlib $ZLIB_VER" "freetype2 -" "fontenc $LIBFONTENC_VER" "xfont2 $LIBXFONT2_VER"; do
		set -- $pc
		v=$(pkg-config --modversion "$1") || die "verify: pkg-config cannot resolve $1 in $SYSROOT"
		if [ "$2" != - ] && [ "$v" != "$2" ]; then
			die "verify: $1.pc says $v, expected $2"
		fi
		say verify "pkg-config $1 $v"
	done
	pkg-config --atleast-version=2.0.1 xfont2 \
		|| die "verify: xfont2 is older than the 2.0.1 xorg-server needs"
	# what the server's configure asks of the static closure
	pkg-config --static --libs xfont2 > "$WORK/xfont2.libs" 2>/dev/null \
		|| die "verify: pkg-config --static --libs xfont2 fails (a Requires.private is missing)"
	say verify "xfont2 static closure: $(cat "$WORK/xfont2.libs")"

	nm=$PREFIX/bin/x86_64-prismos-nm
	[ -x "$nm" ] || nm=nm
	mkdir -p "$WORK"
	chk() { # archive symbol...
		a=$1; shift
		"$nm" -g --defined-only "$SYSROOT/usr/lib/$a" 2>/dev/null \
			| awk '$2 ~ /^[TDBR]$/ { print $3 }' | sort -u > "$WORK/defined.txt"
		for s in "$@"; do
			grep -qx "$s" "$WORK/defined.txt" || die "verify: $a does not define $s"
		done
	}
	chk libz.a inflate deflate crc32 compress uncompress gzopen zlibVersion
	chk libfreetype.a FT_Init_FreeType FT_Done_FreeType FT_New_Face FT_Load_Glyph \
		FT_Get_Char_Index FT_Library_Version
	chk libfontenc.a FontEncFind FontEncDirectory
	"$nm" -g --defined-only "$SYSROOT/usr/lib/libXfont2.a" 2>/dev/null \
		| awk '$2 ~ /^[TDBR]$/ { print $3 }' | sort -u > "$WORK/defined.txt"
	n=$(grep -c '^xfont2_' "$WORK/defined.txt" || true)
	[ "$n" -gt 0 ] || die "verify: libXfont2.a defines no xfont2_* entry point"
	grep -qx xfont2_init "$WORK/defined.txt" \
		|| say verify "WARNING: xfont2_init is not defined -- check the version's libxfont2.h"
	say verify "symbols of zlib, FreeType, libfontenc present; libXfont2 exports $n xfont2_* functions"
}

# ---- stage: test --------------------------------------------------------------
# xfonttest, linked against the four archives: the closure check (libc and
# libm needs of all four answered by mlibc), stripped under the kernel's
# 4 MiB whole-file read.  Copy it into the image and run it under QEMU: it
# prints `xfonttest: N/N checks passed` and exits 0.
do_test() {
	need_toolchain
	for l in libz.a libfreetype.a libfontenc.a libXfont2.a; do
		[ -f "$SYSROOT/usr/lib/$l" ] || die "no $l in $SYSROOT -- run the other stages first"
	done
	mkdir -p "$OUT"
	defs=
	"$PREFIX/bin/x86_64-prismos-nm" -g --defined-only "$SYSROOT/usr/lib/libXfont2.a" 2>/dev/null \
		| awk '$2 == "T" { print $3 }' | grep -qx xfont2_init && defs=-DXFONTTEST_XFONT2
	# shellcheck disable=SC2086
	"$CC" -O2 -Wall $defs -I"$SYSROOT/usr/include" -I"$SYSROOT/usr/include/freetype2" \
		-c "$PORT/xfonttest/xfonttest.c" -o "$OUT/xfonttest.o" \
		|| die "xfonttest.c does not compile against the installed headers"
	lm=
	[ -f "$SYSROOT_T/usr/lib/libm.a" ] && lm=-lm
	"$CC" -o "$OUT/xfonttest" "$OUT/xfonttest.o" \
		-L"$SYSROOT/usr/lib" -lXfont2 -lfontenc -lfreetype -lz $lm \
		|| die "xfonttest does not link against libXfont2 + libfontenc + libfreetype + libz + libc.a"
	"$PREFIX/bin/x86_64-prismos-strip" "$OUT/xfonttest"
	size=$(wc -c < "$OUT/xfonttest")
	[ "$size" -lt 4194304 ] || die "xfonttest is $size bytes, over the kernel's 4 MiB whole-file read"
	say test "$OUT/xfonttest ($size bytes, static PIE) -- copy it into the image and run it"
}

case "$STAGE" in
	all)      do_fetch; do_zlib; do_freetype; do_fontenc; do_xfont2; do_verify; do_test ;;
	fetch)    do_fetch ;;
	zlib)     do_zlib ;;
	freetype) do_freetype ;;
	fontenc)  do_fontenc ;;
	xfont2)   do_xfont2 ;;
	verify)   do_verify ;;
	test)     do_test ;;
	*) echo "unknown stage: $STAGE (try: list)" >&2; exit 2 ;;
esac
