#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# Phase 2 of the GTK3/XFCE chain: D-Bus, XML and text.
#
#   expat       2.7.3   autotools  stream XML parser (D-Bus, Fontconfig)
#   gperf       3.1     host tool  Fontconfig's hash-table generator
#   dbus        1.16.2  meson      libdbus-1 + dbus-daemon (no systemd/selinux/
#                                  apparmor/X11 autolaunch)
#   libxml2     2.13.5  autotools  XML toolkit (at-spi2-core), no ICU/LZMA/
#                                  Python/iconv, zlib enabled
#   fontconfig  2.16.0  meson      Fontconfig on freetype + expat, no
#                                  json-c/uuid/libxml2, tests/tools/docs off
#   fribidi     1.0.16  meson      bidirectional text (Pango/GTK)
#   harfbuzz    11.2.1  meson      text shaping (C++), glib + freetype,
#                                  graphite2/icu/cairo/tests/utilities off
#   cairo       1.18.2  meson      pixman + freetype + fontconfig + xlib,
#                                  PDF/SVG/PS/script off (png+zlib disabled)
#   pango       1.56.1  meson      pango/pangocairo/pangoft2, no libthai/Xft
#
# Everything installs with --prefix=/usr into the shared port sysroot,
# build/xorg-native/sysroot, on top of zlib/freetype/pixman/X11 from the
# earlier ports and GLib/libffi/pcre2 from `make glib`.  The C builds use
# usr/ports/xserver/prism-dyncc; HarfBuzz compiles C++ and uses
# usr/ports/mesa/prism-cc (which links the shared libstdc++).
#
# Usage:
#   sh usr/ports/gtk-deps/build.sh               # every stage, in order
#   sh usr/ports/gtk-deps/build.sh stage <name>  # one stage
#   sh usr/ports/gtk-deps/build.sh list
#
# Environment / flags:
#   --prefix <dir>    toolchain prefix (default build/toolchain/usr)
#   --src <dir>       sources directory (default build/xorg-src)
#   --sysroot <dir>   install root (default build/xorg-native/sysroot)
#   --jobs <n>        parallel jobs (default nproc, capped at 8)
#   EXPAT_VER DBUS_VER LIBXML2_VER FONTCONFIG_VER FRIBIDI_VER
#   HARFBUZZ_VER CAIRO_VER PANGO_VER
#
# Requirements: the toolchain + mlibc sysroot, make xfont and make glib.
# Tarballs already present in the sources directory are used as they are
# (offline builds).
set -e

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
PREFIX=$REPO/build/toolchain/usr
SYSROOT_T=$PREFIX/x86_64-prismos
SRC=$REPO/build/xorg-src
SYSROOT=$REPO/build/xorg-native/sysroot
WORK=$REPO/build/gtk-deps-native
OUT=$REPO/build/gtk-deps-out
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8
GPERF_VER=${GPERF_VER:-3.1}
EXPAT_VER=${EXPAT_VER:-2.7.3}
DBUS_VER=${DBUS_VER:-1.16.2}
LIBXML2_VER=${LIBXML2_VER:-2.13.5}
FONTCONFIG_VER=${FONTCONFIG_VER:-2.16.0}
FRIBIDI_VER=${FRIBIDI_VER:-1.0.16}
HARFBUZZ_VER=${HARFBUZZ_VER:-11.2.1}
CAIRO_VER=${CAIRO_VER:-1.18.2}
PANGO_VER=${PANGO_VER:-1.56.1}
STAGE=all

while [ $# -gt 0 ]; do
	case "$1" in
	--prefix)  PREFIX=$2; SYSROOT_T=$2/x86_64-prismos; shift 2 ;;
	--src)     SRC=$2; shift 2 ;;
	--sysroot) SYSROOT=$2; shift 2 ;;
	--jobs)    JOBS=$2; shift 2 ;;
	stage)     STAGE=$2; shift 2 ;;
	list)      echo "fetch gperf expat dbus libxml2 fontconfig fribidi harfbuzz cairo pango verify test"; exit 0 ;;
	*) echo "usage: $0 [--prefix dir] [--src dir] [--sysroot dir] [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
	esac
done

PORT=$REPO/usr/ports/gtk-deps
CC=$REPO/usr/ports/mesa/prism-cc
DYNCC=$REPO/usr/ports/xserver/prism-dyncc
KPERF=gperf-$GPERF_VER
ED=expat-$EXPAT_VER
BD=dbus-$DBUS_VER
LD=libxml2-$LIBXML2_VER
CD=fontconfig-$FONTCONFIG_VER
FD=fribidi-$FRIBIDI_VER
HD=harfbuzz-$HARFBUZZ_VER
AD=cairo-$CAIRO_VER
GD=pango-$PANGO_VER
say() { printf '[gtk-deps/%s] %s\n' "$1" "$2"; }
die() { echo "ports/gtk-deps: $*" >&2; exit 1; }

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

save_one() { # dir ext url...
	d=$1; exts=$2; shift 2
	[ -f "$SRC/$d/configure" ] || [ -f "$SRC/$d/meson.build" ] && return 0
	f=
	for ext in $exts; do
		if [ -f "$SRC/$d.$ext" ]; then f=$d.$ext; break; fi
	done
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

# teach_triplet dir -- copy a config.sub that knows prismos into every
# config.sub of the tree (libX11's, already taught, is backward compatible).
teach_triplet() { # dir
	good=
	for cand in "$SRC"/libX11-*/config.sub "$SRC"/make-*/build-aux/config.sub; do
		if [ -f "$cand" ] && grep -q 'prismos\*' "$cand"; then
			good=$cand
			break
		fi
	done
	[ -n "$good" ] || die "no taught config.sub found in $SRC (ports/xcore builds libX11)"
	for sub in $(find "$1" -name config.sub); do
		grep -q 'prismos\*' "$sub" && continue
		chmod u+w "$sub"
		cp "$good" "$sub"
	done
}

need_toolchain() {
	[ -x "$PREFIX/bin/x86_64-prismos-gcc" ] \
		|| die "no toolchain in $PREFIX -- run \`make mlibc\` first"
	[ -f "$SYSROOT_T/usr/lib/libc.a" ] \
		|| die "no libc.a in $SYSROOT_T -- run \`make mlibc\` first"
	[ -x "$DYNCC" ] || die "no $DYNCC (the driver of ports/xserver)"
	[ -x "$CC" ] || die "no $CC (the driver of ports/mesa)"
	export PRISM_PREFIX=$PREFIX PRISM_PORTSYS=$SYSROOT
	export PATH="$PREFIX/bin:$PATH"
}

cross_pkgconfig() {
	unset PKG_CONFIG_PATH
	export PKG_CONFIG_SYSROOT_DIR=$SYSROOT
	export PKG_CONFIG_LIBDIR=$SYSROOT/usr/lib/pkgconfig:$SYSROOT/usr/share/pkgconfig
}

need_meson() {
	command -v meson >/dev/null || die "no meson on the host"
	command -v ninja >/dev/null || die "no ninja on the host"
}

# write_cross file [cpp] -- meson cross file for the sysroot
write_cross() { # file
	nm=$PREFIX/bin/x86_64-prismos-nm
	{
		echo "[binaries]"
		echo "c = '$DYNCC'"
		if [ "$2" = cpp ]; then
			echo "cpp = '$CC'"
		else
			echo "cpp = '$CC'"
		fi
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
		echo "c_args = ['-I$SYSROOT/usr/include']"
		echo "c_link_args = ['-L$SYSROOT/usr/lib']"
		echo "cpp_args = ['-I$SYSROOT/usr/include']"
		echo "cpp_link_args = ['-L$SYSROOT/usr/lib']"
	} > "$1"
}

# make_clean_tree src-name dst-name -- copy source to WORK and teach it
make_clean_tree() { # dst src-dir
	rm -rf "$WORK/$1"
	mkdir -p "$WORK"
	cp -R "$2" "$WORK/$1"
	chmod -R u+w "$WORK/$1"
	teach_triplet "$WORK/$1"
}

# libtool uses the host_os it was configured for; teach generated configure
# the prismos* case (same edits as ports/glib).
teach_libtool() { # configure
	sed -i \
		-e 's/lt_prog_compiler_can_build_shared=no/lt_prog_compiler_can_build_shared=yes/g' \
		-e '/prismos/!s/linux\*)/linux*|prismos*)/g' \
		-e '/prismos/!s/linux\* |/linux* | prismos* |/g' \
		"$1"
}

install_clean() { # name
	find "$SYSROOT/usr/lib" -name '*.la' -exec rm -f {} + 2>/dev/null || true
}

# ---- stage: fetch -------------------------------------------------------------
do_fetch() {
	mkdir -p "$SRC"
	EXPAT_TAG=$(printf '%s' "$EXPAT_VER" | tr '.' '_')
	[ -f "$SRC/$KPERF/configure" ] || save_one "$KPERF" "tar.gz tar.xz" \
		"https://ftp.gnu.org/gnu/gperf/$KPERF.tar.gz" \
		"https://mirrors.kernel.org/gnu/gperf/$KPERF.tar.gz"
	save_one "$ED" "tar.xz tar.gz" \
		"https://github.com/libexpat/libexpat/releases/download/R_$EXPAT_TAG/$ED.tar.xz"
	save_one "$BD" "tar.xz tar.gz" \
		"https://dbus.freedesktop.org/releases/dbus/$BD.tar.xz"
	save_one "$LD" "tar.xz tar.gz" \
		"https://download.gnome.org/sources/libxml2/${LIBXML2_VER%.*}/$LD.tar.xz"
	save_one "$CD" "tar.xz tar.gz" \
		"https://www.freedesktop.org/software/fontconfig/release/$CD.tar.xz"
	save_one "$FD" "tar.xz tar.gz" \
		"https://github.com/fribidi/fribidi/releases/download/v$FRIBIDI_VER/$FD.tar.xz"
	save_one "$HD" "tar.xz tar.gz" \
		"https://github.com/harfbuzz/harfbuzz/releases/download/$HARFBUZZ_VER/$HD.tar.xz"
	save_one "$AD" "tar.xz tar.gz" \
		"https://cairographics.org/releases/$AD.tar.xz"
	save_one "$GD" "tar.xz tar.gz" \
		"https://download.gnome.org/sources/pango/${PANGO_VER%.*}/$GD.tar.xz"
	[ -f "$SRC/$ED/configure" ] || die "$ED has no configure"
	[ -f "$SRC/$BD/meson.build" ] || die "$BD has no meson.build"
	[ -f "$SRC/$LD/configure" ] || die "$LD has no configure"
	[ -f "$SRC/$CD/meson.build" ] || die "$CD has no meson.build"
	[ -f "$SRC/$FD/meson.build" ] || die "$FD has no meson.build"
	[ -f "$SRC/$HD/meson.build" ] || die "$HD has no meson.build"
	[ -f "$SRC/$AD/meson.build" ] || die "$AD has no meson.build"
	[ -f "$SRC/$GD/meson.build" ] || die "$GD has no meson.build"
	teach_triplet "$SRC/$ED"
	teach_triplet "$SRC/$LD"
	say fetch "sources ready ($KPERF $ED $BD $LD $CD $FD $HD $AD $GD), config.sub taught x86_64-prismos"
}

# ---- stage: gperf -------------------------------------------------------------
# Host tool: Fontconfig 2.16 always runs gperf to generate fcobjshash.h and
# its only fallback is a meson subproject (disabled offline).  Build the
# release natively into $WORK/host; the fontconfig stage puts it on PATH.
do_gperf() {
	[ -f "$SRC/$KPERF/configure" ] || die "no $SRC/$KPERF -- run stage fetch first"
	[ -x "$WORK/host/bin/gperf" ] && { say gperf "$WORK/host/bin/gperf already built"; return 0; }
	mkdir -p "$WORK"
	rm -rf "$WORK/gperf-host"
	cp -R "$SRC/$KPERF" "$WORK/gperf-host"
	chmod -R u+w "$WORK/gperf-host"
	cd "$WORK/gperf-host"
	say gperf "host configure/make ($KPERF)"
	sh ./configure --prefix="$WORK/host" \
		> "$WORK/gperf-configure.log" 2>&1 \
		|| { tail -n 40 "$WORK/gperf-configure.log" >&2; die "gperf host configure failed"; }
	make -j"$JOBS" > "$WORK/gperf-build.log" 2>&1 \
		|| { tail -n 40 "$WORK/gperf-build.log" >&2; die "gperf host build failed"; }
	make install > "$WORK/gperf-install.log" 2>&1 \
		|| { tail -n 30 "$WORK/gperf-install.log" >&2; die "gperf host install failed"; }
	[ -x "$WORK/host/bin/gperf" ] || die "gperf host install did not produce $WORK/host/bin/gperf"
	say gperf "$WORK/host/bin/gperf ready"
}

# ---- stage: expat -------------------------------------------------------------
do_expat() {
	need_toolchain
	[ -f "$SRC/$ED/configure" ] || die "no $SRC/$ED -- run stage fetch first"
	make_clean_tree expat "$SRC/$ED"
	sd=$WORK/expat
	teach_libtool "$sd/configure"
	touch "$sd/configure" "$sd/aclocal.m4" "$sd/Makefile.in" "$sd/config.h.in" 2>/dev/null || true
	build=$(sh "$sd/conftools/config.guess")
	cd "$sd"
	cross_pkgconfig
	say expat "configure --host=x86_64-prismos"
	env CC="$DYNCC" \
	    AR="$PREFIX/bin/x86_64-prismos-ar" \
	    RANLIB="$PREFIX/bin/x86_64-prismos-ranlib" \
	    NM="$PREFIX/bin/x86_64-prismos-nm" \
	    STRIP="$PREFIX/bin/x86_64-prismos-strip" \
	    CFLAGS="-O2 -fPIC" \
	    CPPFLAGS="-I$SYSROOT/usr/include" \
	    LDFLAGS="-L$SYSROOT/usr/lib" \
	"$sd/configure" \
		--build="$build" --host=x86_64-prismos --prefix=/usr --libdir=/usr/lib \
		--enable-shared --enable-static --disable-dependency-tracking \
		--disable-maintainer-mode \
		--without-xmlwf --without-examples --without-tests --without-docbook \
		--without-getrandom \
		> "$WORK/expat-configure.log" 2>&1 \
		|| { tail -n 40 "$WORK/expat-configure.log" >&2; die "expat configure failed (log: $WORK/expat-configure.log, config.log in $sd)"; }
	say expat "make -j$JOBS"
	make -j"$JOBS" > "$WORK/expat-build.log" 2>&1 \
		|| { tail -n 40 "$WORK/expat-build.log" >&2; die "expat build failed (log: $WORK/expat-build.log)"; }
	make install DESTDIR="$SYSROOT" > "$WORK/expat-install.log" 2>&1 \
		|| { tail -n 30 "$WORK/expat-install.log" >&2; die "expat install failed (log: $WORK/expat-install.log)"; }
	install_clean
	say expat "$ED -> $SYSROOT"
}

# ---- stage: dbus --------------------------------------------------------------
do_dbus() {
	need_toolchain
	need_meson
	[ -f "$SRC/$BD/meson.build" ] || die "no $SRC/$BD -- run stage fetch first"
	[ -f "$SYSROOT/usr/lib/pkgconfig/expat.pc" ] || die "dbus needs expat in $SYSROOT -- run stage expat first"
	mkdir -p "$WORK"
	rm -rf "$WORK/dbus-build"
	write_cross "$WORK/dbus-cross.txt"
	cross_pkgconfig
	say dbus "meson setup (no systemd/selinux/apparmor X11 autolaunch)"
	meson setup "$WORK/dbus-build" "$SRC/$BD" --cross-file "$WORK/dbus-cross.txt" \
		--prefix=/usr --libdir=lib --buildtype=release --wrap-mode=nodownload \
		-Ddefault_library=both \
		-Dapparmor=disabled -Dselinux=disabled -Dsystemd=disabled \
		-Dlibaudit=disabled -Dx11_autolaunch=disabled \
		-Dlaunchd=disabled -Dkqueue=disabled \
		-Ddoxygen_docs=disabled -Dducktype_docs=disabled \
		-Dxml_docs=disabled -Dqt_help=disabled \
		-Dmodular_tests=disabled -Dinstalled_tests=false \
		-Dintrusive_tests=false -Dasserts=false \
		-Dmessage_bus=true -Dtools=true -Dtraditional_activation=true \
		-Drelocation=disabled -Dstats=true \
		-Depoll=disabled -Dinotify=disabled \
		-Ddbus_daemondir=/usr/bin \
		-Druntime_dir=/run -Dsystem_socket=/run/dbus/system_bus_socket \
		-Dsystem_pid_file=/run/dbus/pid \
		-Dsession_socket_dir=/run/user \
		> "$WORK/dbus-setup.log" 2>&1 \
		|| { tail -n 80 "$WORK/dbus-setup.log" >&2; die "dbus meson setup failed (log: $WORK/dbus-setup.log)"; }
	say dbus "ninja -j$JOBS"
	ninja -C "$WORK/dbus-build" -j"$JOBS" > "$WORK/dbus-build.log" 2>&1 \
		|| { tail -n 60 "$WORK/dbus-build.log" >&2; die "dbus build failed (log: $WORK/dbus-build.log)"; }
	DESTDIR="$SYSROOT" meson install -C "$WORK/dbus-build" --no-rebuild \
		> "$WORK/dbus-install.log" 2>&1 \
		|| { tail -n 40 "$WORK/dbus-install.log" >&2; die "dbus install failed (log: $WORK/dbus-install.log)"; }
	install_clean
	say dbus "$BD -> $SYSROOT"
}

# ---- stage: libxml2 -----------------------------------------------------------
do_libxml2() {
	need_toolchain
	[ -f "$SRC/$LD/configure" ] || die "no $SRC/$LD -- run stage fetch first"
	[ -f "$SYSROOT/usr/lib/libz.a" ] || die "libxml2 needs zlib in $SYSROOT -- run make xfont first"
	make_clean_tree libxml2 "$SRC/$LD"
	sd=$WORK/libxml2
	teach_libtool "$sd/configure"
	touch "$sd/configure" "$sd/aclocal.m4" "$sd/Makefile.in" "$sd/config.h.in" 2>/dev/null || true
	build=$(sh "$sd/config.guess")
	cd "$sd"
	cross_pkgconfig
	say libxml2 "configure --host=x86_64-prismos (zlib, no iconv/python/lzma/icu)"
	env CC="$DYNCC" \
	    AR="$PREFIX/bin/x86_64-prismos-ar" \
	    RANLIB="$PREFIX/bin/x86_64-prismos-ranlib" \
	    NM="$PREFIX/bin/x86_64-prismos-nm" \
	    STRIP="$PREFIX/bin/x86_64-prismos-strip" \
	    CFLAGS="-O2 -fPIC" \
	    CPPFLAGS="-I$SYSROOT/usr/include" \
	    LDFLAGS="-L$SYSROOT/usr/lib" \
	"$sd/configure" \
		--build="$build" --host=x86_64-prismos --prefix=/usr --libdir=/usr/lib \
		--enable-shared --enable-static --disable-dependency-tracking \
		--disable-maintainer-mode \
		--without-python --without-lzma --without-icu --without-iconv \
		--without-readline --with-zlib --without-http --without-ftp \
		> "$WORK/libxml2-configure.log" 2>&1 \
		|| { tail -n 50 "$WORK/libxml2-configure.log" >&2; die "libxml2 configure failed (log: $WORK/libxml2-configure.log, config.log in $sd)"; }
	say libxml2 "make -j$JOBS"
	make -j"$JOBS" > "$WORK/libxml2-build.log" 2>&1 \
		|| { tail -n 50 "$WORK/libxml2-build.log" >&2; die "libxml2 build failed (log: $WORK/libxml2-build.log)"; }
	make install DESTDIR="$SYSROOT" > "$WORK/libxml2-install.log" 2>&1 \
		|| { tail -n 30 "$WORK/libxml2-install.log" >&2; die "libxml2 install failed (log: $WORK/libxml2-install.log)"; }
	install_clean
	say libxml2 "$LD -> $SYSROOT"
}

# ---- stage: fontconfig --------------------------------------------------------
do_fontconfig() {
	need_toolchain
	need_meson
	[ -f "$SRC/$CD/meson.build" ] || die "no $SRC/$CD -- run stage fetch first"
	for pc in expat.pc freetype2.pc; do
		[ -f "$SYSROOT/usr/lib/pkgconfig/$pc" ] \
			|| die "fontconfig needs $pc in $SYSROOT -- run expat and make xfont first"
	done
	make_clean_tree fontconfig "$SRC/$CD"
	# mlibc's statfs is Linux's layout but the compiler defines __prismos__
	# rather than __linux__: take the Linux f_type branch in fcstat.c.
	sed -i \
		-e 's/defined(__linux__))/defined(__linux__) || defined(__prismos__))/g' \
		-e 's/defined(__linux__) || defined (__EMSCRIPTEN__)/defined(__linux__) || defined(__prismos__) || defined (__EMSCRIPTEN__)/g' \
		"$WORK/fontconfig/src/fcstat.c"
	if ! command -v gperf >/dev/null 2>&1; then
		[ -x "$WORK/host/bin/gperf" ] \
			|| die "fontconfig needs gperf -- run stage gperf first"
		PATH="$WORK/host/bin:$PATH"
		export PATH
	fi
	mkdir -p "$WORK"
	rm -rf "$WORK/fontconfig-build"
	write_cross "$WORK/fontconfig-cross.txt"
	cross_pkgconfig
	say fontconfig "meson setup (expat backend, no json-c/uuid/libxml2, tests/tools/docs off)"
	meson setup "$WORK/fontconfig-build" "$WORK/fontconfig" --cross-file "$WORK/fontconfig-cross.txt" \
		--prefix=/usr --libdir=lib --buildtype=release --wrap-mode=nodownload \
		-Ddefault_library=both \
		-Dxml-backend=expat \
		-Ddoc=disabled -Ddoc-txt=disabled -Ddoc-man=disabled \
		-Ddoc-pdf=disabled -Ddoc-html=disabled \
		-Dnls=disabled -Dtests=disabled -Dtools=disabled \
		-Dcache-build=disabled -Diconv=disabled -Dfontations=disabled \
		> "$WORK/fontconfig-setup.log" 2>&1 \
		|| { tail -n 80 "$WORK/fontconfig-setup.log" >&2; die "fontconfig meson setup failed (log: $WORK/fontconfig-setup.log)"; }
	say fontconfig "ninja -j$JOBS"
	ninja -C "$WORK/fontconfig-build" -j"$JOBS" > "$WORK/fontconfig-build.log" 2>&1 \
		|| { tail -n 60 "$WORK/fontconfig-build.log" >&2; die "fontconfig build failed (log: $WORK/fontconfig-build.log)"; }
	DESTDIR="$SYSROOT" meson install -C "$WORK/fontconfig-build" --no-rebuild \
		> "$WORK/fontconfig-install.log" 2>&1 \
		|| { tail -n 40 "$WORK/fontconfig-install.log" >&2; die "fontconfig install failed (log: $WORK/fontconfig-install.log)"; }
	install_clean
	say fontconfig "$CD -> $SYSROOT"
}

# ---- stage: fribidi -----------------------------------------------------------
do_fribidi() {
	need_toolchain
	need_meson
	[ -f "$SRC/$FD/meson.build" ] || die "no $SRC/$FD -- run stage fetch first"
	mkdir -p "$WORK"
	rm -rf "$WORK/fribidi-build"
	write_cross "$WORK/fribidi-cross.txt"
	cross_pkgconfig
	say fribidi "meson setup (docs/bin/tests off)"
	meson setup "$WORK/fribidi-build" "$SRC/$FD" --cross-file "$WORK/fribidi-cross.txt" \
		--prefix=/usr --libdir=lib --buildtype=release --wrap-mode=nodownload \
		-Ddefault_library=both \
		-Ddocs=false -Dbin=false -Dtests=false \
		> "$WORK/fribidi-setup.log" 2>&1 \
		|| { tail -n 80 "$WORK/fribidi-setup.log" >&2; die "fribidi meson setup failed (log: $WORK/fribidi-setup.log)"; }
	say fribidi "ninja -j$JOBS"
	ninja -C "$WORK/fribidi-build" -j"$JOBS" > "$WORK/fribidi-build.log" 2>&1 \
		|| { tail -n 60 "$WORK/fribidi-build.log" >&2; die "fribidi build failed (log: $WORK/fribidi-build.log)"; }
	DESTDIR="$SYSROOT" meson install -C "$WORK/fribidi-build" --no-rebuild \
		> "$WORK/fribidi-install.log" 2>&1 \
		|| { tail -n 40 "$WORK/fribidi-install.log" >&2; die "fribidi install failed (log: $WORK/fribidi-install.log)"; }
	install_clean
	say fribidi "$FD -> $SYSROOT"
}

# ---- stage: harfbuzz ----------------------------------------------------------
do_harfbuzz() {
	need_toolchain
	need_meson
	[ -f "$SRC/$HD/meson.build" ] || die "no $SRC/$HD -- run stage fetch first"
	for pc in glib-2.0.pc gobject-2.0.pc freetype2.pc; do
		[ -f "$SYSROOT/usr/lib/pkgconfig/$pc" ] \
			|| die "harfbuzz needs $pc in $SYSROOT -- run make glib and make xfont first"
	done
	mkdir -p "$WORK"
	rm -rf "$WORK/harfbuzz-build"
	write_cross "$WORK/harfbuzz-cross.txt" cpp
	cross_pkgconfig
	say harfbuzz "meson setup (C++, glib+freetype, graphite2/icu/cairo/tests off)"
	meson setup "$WORK/harfbuzz-build" "$SRC/$HD" --cross-file "$WORK/harfbuzz-cross.txt" \
		--prefix=/usr --libdir=lib --buildtype=release --wrap-mode=nodownload \
		-Ddefault_library=both \
		-Dglib=enabled -Dfreetype=enabled \
		-Dgobject=disabled -Dicu=disabled -Dgraphite2=disabled -Dgraphite=disabled \
		-Dcairo=disabled -Dchafa=disabled -Dfontations=disabled \
		-Dgdi=disabled -Ddirectwrite=disabled -Dcoretext=disabled \
		-Dharfruzz=disabled -Dwasm=disabled \
		-Dtests=disabled -Dintrospection=disabled -Ddocs=disabled \
		-Dutilities=disabled -Dbenchmark=disabled -Ddoc_tests=false \
		> "$WORK/harfbuzz-setup.log" 2>&1 \
		|| { tail -n 100 "$WORK/harfbuzz-setup.log" >&2; die "harfbuzz meson setup failed (log: $WORK/harfbuzz-setup.log)"; }
	say harfbuzz "ninja -j$JOBS"
	ninja -C "$WORK/harfbuzz-build" -j"$JOBS" > "$WORK/harfbuzz-build.log" 2>&1 \
		|| { tail -n 80 "$WORK/harfbuzz-build.log" >&2; die "harfbuzz build failed (log: $WORK/harfbuzz-build.log)"; }
	DESTDIR="$SYSROOT" meson install -C "$WORK/harfbuzz-build" --no-rebuild \
		> "$WORK/harfbuzz-install.log" 2>&1 \
		|| { tail -n 40 "$WORK/harfbuzz-install.log" >&2; die "harfbuzz install failed (log: $WORK/harfbuzz-install.log)"; }
	install_clean
	say harfbuzz "$HD -> $SYSROOT"
}

# ---- stage: cairo -------------------------------------------------------------
do_cairo() {
	need_toolchain
	need_meson
	[ -f "$SRC/$AD/meson.build" ] || die "no $SRC/$AD -- run stage fetch first"
	for pc in pixman-1.pc freetype2.pc fontconfig.pc x11.pc xext.pc xrender.pc glib-2.0.pc gobject-2.0.pc; do
		[ -f "$SYSROOT/usr/lib/pkgconfig/$pc" ] \
			|| die "cairo needs $pc in $SYSROOT -- run earlier stages/ports first"
	done
	mkdir -p "$WORK"
	rm -rf "$WORK/cairo-build"
	write_cross "$WORK/cairo-cross.txt"
	cross_pkgconfig
	# cairo 1.18 has no pdf/ps/svg/script switches: those surfaces follow
	# zlib (script/ps/pdf) and libpng (svg).  Both are disabled on purpose.
	say cairo "meson setup (xlib, freetype, fontconfig, glib; png/zlib off so PDF/SVG/PS/script off)"
	meson setup "$WORK/cairo-build" "$SRC/$AD" --cross-file "$WORK/cairo-cross.txt" \
		--prefix=/usr --libdir=lib --buildtype=release --wrap-mode=nodownload \
		-Ddefault_library=both \
		-Dxlib=enabled -Dxcb=disabled -Dxlib-xcb=disabled \
		-Dfreetype=enabled -Dfontconfig=enabled -Dglib=enabled \
		-Dpng=disabled -Dzlib=disabled -Dspectre=disabled \
		-Ddwrite=disabled -Dquartz=disabled -Dtee=disabled \
		-Dgtk2-utils=disabled -Dsymbol-lookup=disabled \
		-Dtests=disabled -Dgtk_doc=false \
		> "$WORK/cairo-setup.log" 2>&1 \
		|| { tail -n 100 "$WORK/cairo-setup.log" >&2; die "cairo meson setup failed (log: $WORK/cairo-setup.log)"; }
	say cairo "ninja -j$JOBS"
	ninja -C "$WORK/cairo-build" -j"$JOBS" > "$WORK/cairo-build.log" 2>&1 \
		|| { tail -n 80 "$WORK/cairo-build.log" >&2; die "cairo build failed (log: $WORK/cairo-build.log)"; }
	DESTDIR="$SYSROOT" meson install -C "$WORK/cairo-build" --no-rebuild \
		> "$WORK/cairo-install.log" 2>&1 \
		|| { tail -n 40 "$WORK/cairo-install.log" >&2; die "cairo install failed (log: $WORK/cairo-install.log)"; }
	install_clean
	say cairo "$AD -> $SYSROOT"
}

# ---- stage: pango -------------------------------------------------------------
do_pango() {
	need_toolchain
	need_meson
	[ -f "$SRC/$GD/meson.build" ] || die "no $SRC/$GD -- run stage fetch first"
	for pc in glib-2.0.pc gobject-2.0.pc gio-2.0.pc cairo.pc \
		  harfbuzz.pc fribidi.pc freetype2.pc fontconfig.pc; do
		[ -f "$SYSROOT/usr/lib/pkgconfig/$pc" ] \
			|| die "pango needs $pc in $SYSROOT -- run earlier stages/ports first"
	done
	mkdir -p "$WORK"
	rm -rf "$WORK/pango-build"
	write_cross "$WORK/pango-cross.txt"
	cross_pkgconfig
	say pango "meson setup (pangocairo+pangoft2, no libthai/Xft)"
	meson setup "$WORK/pango-build" "$SRC/$GD" --cross-file "$WORK/pango-cross.txt" \
		--prefix=/usr --libdir=lib --buildtype=release --wrap-mode=nodownload \
		-Ddefault_library=both \
		-Ddocumentation=false -Dgtk_doc=false -Dman-pages=false \
		-Dintrospection=disabled -Dbuild-testsuite=false -Dbuild-examples=false \
		-Dfontconfig=enabled -Dfreetype=enabled -Dcairo=enabled \
		-Dlibthai=disabled -Dxft=disabled -Dsysprof=disabled \
		> "$WORK/pango-setup.log" 2>&1 \
		|| { tail -n 100 "$WORK/pango-setup.log" >&2; die "pango meson setup failed (log: $WORK/pango-setup.log)"; }
	say pango "ninja -j$JOBS"
	ninja -C "$WORK/pango-build" -j"$JOBS" > "$WORK/pango-build.log" 2>&1 \
		|| { tail -n 80 "$WORK/pango-build.log" >&2; die "pango build failed (log: $WORK/pango-build.log)"; }
	DESTDIR="$SYSROOT" meson install -C "$WORK/pango-build" --no-rebuild \
		> "$WORK/pango-install.log" 2>&1 \
		|| { tail -n 40 "$WORK/pango-install.log" >&2; die "pango install failed (log: $WORK/pango-install.log)"; }
	install_clean
	say pango "$GD -> $SYSROOT"
}

# ---- stage: verify ------------------------------------------------------------
do_verify() {
	need_toolchain
	cross_pkgconfig
	command -v pkg-config >/dev/null || die "verify: no pkg-config on the host"

	for h in expat.h libxml2/libxml/parser.h libxml2/libxml/xmlversion.h \
		 fontconfig/fontconfig.h fribidi/fribidi.h \
		 harfbuzz/hb.h harfbuzz/hb-ft.h harfbuzz/hb-glib.h \
		 cairo/cairo.h cairo/cairo-xlib.h cairo/cairo-ft.h \
		 pango-1.0/pango/pango.h pango-1.0/pango/pangocairo.h \
		 pango-1.0/pango/pangoft2.h; do
		[ -f "$SYSROOT/usr/include/$h" ] \
			|| die "verify: $SYSROOT/usr/include/$h is missing"
	done
	for l in libexpat.a libexpat.so libdbus-1.a libdbus-1.so \
		 libxml2.a libxml2.so libfontconfig.a libfontconfig.so \
		 libfribidi.a libfribidi.so libharfbuzz.a libharfbuzz.so \
		 libcairo.a libcairo.so libpango-1.0.a libpango-1.0.so \
		 libpangocairo-1.0.a libpangocairo-1.0.so \
		 libpangoft2-1.0.a libpangoft2-1.0.so; do
		[ -e "$SYSROOT/usr/lib/$l" ] || die "verify: $SYSROOT/usr/lib/$l is missing"
	done
	[ -x "$SYSROOT/usr/bin/dbus-daemon" ] || die "verify: dbus-daemon is not installed"
	say verify "headers, libraries and dbus-daemon are in the sysroot"

	for mod in "expat 2.7.3" "dbus-1 1.16.2" "libxml-2.0 2.13.5" \
		   "fontconfig 2.16.0" "fribidi 1.0.16" "harfbuzz 11.2.1" \
		   "cairo 1.18.2" "pango 1.56.1" "pangocairo 1.56.1" \
		   "pangoft2 1.56.1"; do
		set -- $mod
		v=$(pkg-config --modversion "$1") \
			|| die "verify: pkg-config cannot resolve $1 in $SYSROOT"
		[ "$v" = "$2" ] || die "verify: $1.pc says $v, expected $2"
		say verify "pkg-config $1 $v"
	done

	# The pangoft2/pangocairo pkg-config requires must resolve without
	# falling back to the build host.
	for mod in "pango" "pangocairo" "pangoft2"; do
		pkg-config --static --libs "$mod" > "$WORK/$mod.libs" 2>/dev/null \
			|| die "verify: pkg-config --static --libs $mod fails"
	done
	for bad in pangoxft.pc cairo-pdf.pc cairo-ps.pc cairo-script.pc cairo-svg.pc; do
		if [ -f "$SYSROOT/usr/lib/pkgconfig/$bad" ]; then
			die "verify: $bad was built although its feature is disabled"
		fi
	done
	say verify "static closures resolve; forbidden backends are absent"

	nm=$PREFIX/bin/x86_64-prismos-nm
	[ -x "$nm" ] || nm=nm
	chk() { # archive symbol...
		a=$1; shift
		"$nm" -g --defined-only "$SYSROOT/usr/lib/$a" 2>/dev/null \
			| awk '$2 ~ /^[TDBR]$/ { print $3 }' | sort -u > "$WORK/defined.txt"
		for s in "$@"; do
			grep -qx "$s" "$WORK/defined.txt" \
				|| die "verify: $a does not define $s"
		done
	}
	chk libexpat.a XML_ParserCreate XML_Parse XML_ParserFree
	chk libdbus-1.a dbus_bus_get dbus_message_new_method_call \
		dbus_connection_send dbus_connection_close
	chk libxml2.a xmlReadMemory xmlFreeDoc xmlXPathNewContext xmlNodeGetContent
	chk libfontconfig.a FcInit FcFontMatch FcPatternCreate FcConfigGetCurrent
	chk libfribidi.a fribidi_log2vis fribidi_get_bidi_types
	chk libharfbuzz.a hb_buffer_create hb_shape hb_font_create hb_ft_font_create
	chk libcairo.a cairo_create cairo_xlib_surface_create cairo_ft_font_face_create_for_ft_face
	chk libpango-1.0.a pango_layout_new pango_font_description_from_string
	chk libpangocairo-1.0.a pango_cairo_show_layout pango_cairo_create_layout
	chk libpangoft2-1.0.a pango_ft2_font_map_new
	say verify "exported symbols checked in all archives"
}

# ---- stage: test --------------------------------------------------------------
do_test() {
	need_toolchain
	cross_pkgconfig
	for l in libexpat.so libdbus-1.so libxml2.so libfontconfig.so \
		 libfribidi.so libharfbuzz.so libcairo.so libpango-1.0.so \
		 libpangocairo-1.0.so libpangoft2-1.0.so; do
		[ -e "$SYSROOT/usr/lib/$l" ] || die "no $l in $SYSROOT -- run the other stages first"
	done
	mkdir -p "$OUT"
	cflags=$(pkg-config --cflags expat dbus-1 libxml-2.0 fontconfig fribidi harfbuzz cairo pango pangocairo pangoft2)
	# shellcheck disable=SC2086
	"$CC" -O2 -Wall $cflags \
		-c "$PORT/gtkdeps-test/gtkdeps-test.c" -o "$OUT/gtkdeps-test.o" \
		|| die "gtkdeps-test.c does not compile against the installed headers"
	"$DYNCC" -o "$OUT/gtkdeps-test" "$OUT/gtkdeps-test.o" \
		"$SYSROOT/usr/lib/libexpat.so" \
		"$SYSROOT/usr/lib/libdbus-1.so" \
		"$SYSROOT/usr/lib/libxml2.so" \
		"$SYSROOT/usr/lib/libfontconfig.so" \
		"$SYSROOT/usr/lib/libfribidi.so" \
		"$SYSROOT/usr/lib/libharfbuzz.so" \
		"$SYSROOT/usr/lib/libcairo.so" \
		"$SYSROOT/usr/lib/libpangocairo-1.0.so" \
		"$SYSROOT/usr/lib/libpangoft2-1.0.so" \
		"$SYSROOT/usr/lib/libpango-1.0.so" \
		"$SYSROOT/usr/lib/libgobject-2.0.so" \
		"$SYSROOT/usr/lib/libglib-2.0.so" \
		|| die "gtkdeps-test does not link against the phase 2 shared libraries"
	"$PREFIX/bin/x86_64-prismos-strip" "$OUT/gtkdeps-test"
	say test "$OUT/gtkdeps-test ($(wc -c < "$OUT/gtkdeps-test") bytes, dynamic PIE) -- copy it into the image and run it"
}

case "$STAGE" in
	all)       do_fetch; do_gperf; do_expat; do_dbus; do_libxml2; do_fontconfig; do_fribidi; do_harfbuzz; do_cairo; do_pango; do_verify; do_test ;;
	fetch)     do_fetch ;;
	gperf)     do_gperf ;;
	expat)     do_expat ;;
	dbus)      do_dbus ;;
	libxml2)   do_libxml2 ;;
	fontconfig) do_fontconfig ;;
	fribidi)   do_fribidi ;;
	harfbuzz)  do_harfbuzz ;;
	cairo)     do_cairo ;;
	pango)     do_pango ;;
	verify)    do_verify ;;
	test)      do_test ;;
	*) echo "unknown stage: $STAGE (try: list)" >&2; exit 2 ;;
esac
