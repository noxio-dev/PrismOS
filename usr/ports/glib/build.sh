#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# The GLib/GIO foundation of the GTK3/XFCE chain.
#
#   compat   minimal iconv + libintl shims (mlibc has neither): headers,
#            libiconv.a / libintl.a and iconv.pc / intl.pc in the sysroot
#   libffi   3.4.7  libffi.pc, libffi.so / libffi.a
#   pcre2    10.45  libpcre2-8 (8-bit only, no JIT) + libpcre2-posix
#   glib     2.82.4 GLib, GObject, GIO, GModule, GThread, GIRepository
#                   (static + shared, cross meson build)
#
# Everything is installed with --prefix=/usr into the shared port sysroot,
# build/xorg-native/sysroot, on top of zlib from ports/xfont.  The build
# driver is usr/ports/xserver/prism-dyncc (shared DSOs + dynamic PIE links
# through ports/libdrm/prism-cc); autotools packages are configured with
# --host=x86_64-prismos after their config.sub was taught the triplet.
#
# GLib is configured with every optional dependency the port sysroot does
# not have switched off (libmount, selinux, xattr, introspection, man pages,
# dtrace/systemtap, sysprof, libelf, tests, docs, nls), and needs the three
# libraries above plus zlib, iconv and intl.  The gvdb copylib comes from
# GLib's own subprojects/gvdb directory, nothing is fetched by meson.
#
# Usage:
#   sh usr/ports/glib/build.sh               # every stage, in order
#   sh usr/ports/glib/build.sh stage <name>  # one stage
#   sh usr/ports/glib/build.sh list
#
# Environment / flags:
#   --prefix <dir>    toolchain prefix (default build/toolchain/usr)
#   --src <dir>       sources directory (default build/xorg-src)
#   --sysroot <dir>   install root (default build/xorg-native/sysroot)
#   --jobs <n>        parallel jobs (default nproc, capped at 8)
#   LIBFFI_VER PCRE2_VER GLIB_VER
#
# Requirements: what `make mlibc` needed, plus meson >= 1.2 + ninja,
# pkg-config, curl, tar (+ gzip / xz), make, sh.  Tarballs already present
# in the sources directory are used as they are (offline builds).
set -e

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
PREFIX=$REPO/build/toolchain/usr
SYSROOT_T=$PREFIX/x86_64-prismos
SRC=$REPO/build/xorg-src
SYSROOT=$REPO/build/xorg-native/sysroot
WORK=$REPO/build/glib-native
OUT=$REPO/build/glib-out
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8
LIBFFI_VER=${LIBFFI_VER:-3.4.7}
PCRE2_VER=${PCRE2_VER:-10.45}
GLIB_VER=${GLIB_VER:-2.82.4}
STAGE=all

while [ $# -gt 0 ]; do
	case "$1" in
	--prefix)  PREFIX=$2; SYSROOT_T=$2/x86_64-prismos; shift 2 ;;
	--src)     SRC=$2; shift 2 ;;
	--sysroot) SYSROOT=$2; shift 2 ;;
	--jobs)    JOBS=$2; shift 2 ;;
	stage)     STAGE=$2; shift 2 ;;
	list)      echo "fetch compat libffi pcre2 glib verify test"; exit 0 ;;
	*) echo "usage: $0 [--prefix dir] [--src dir] [--sysroot dir] [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
	esac
done

PORT=$REPO/usr/ports/glib
PATCHES=$PORT/patches
CC=$REPO/usr/ports/libdrm/prism-cc
DYNCC=$REPO/usr/ports/xserver/prism-dyncc
FD=libffi-$LIBFFI_VER
PD=pcre2-$PCRE2_VER
GD=glib-$GLIB_VER
say() { printf '[glib/%s] %s\n' "$1" "$2"; }
die() { echo "ports/glib: $*" >&2; exit 1; }

# fetch_tar file url [url ...] -- --fail so an HTTP error page is never
# saved under the tarball's name, `tar tf` to reject anything that is not
# an archive (same discipline as ports/xfont).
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

# find_tar dir ext... -- echoes the tarball of dir already in $SRC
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

# teach_triplet dir -- copy a config.sub that knows prismos into every
# config.sub of the tree (libX11's, already taught, is backward
# compatible).  config.guess is only used for --build and stays upstream's.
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

# need_toolchain -- toolchain + mlibc sysroot + the shared port sysroot
# driver, same checks as ports/xfont.
need_toolchain() {
	[ -x "$PREFIX/bin/x86_64-prismos-gcc" ] \
		|| die "no toolchain in $PREFIX -- run \`make mlibc\` first"
	[ -f "$SYSROOT_T/usr/lib/libc.a" ] \
		|| die "no libc.a in $SYSROOT_T -- run \`make mlibc\` first"
	[ -x "$CC" ] || die "no $CC (the driver of ports/libdrm)"
	[ -x "$DYNCC" ] || die "no $DYNCC (the driver of ports/xserver)"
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

# ---- stage: fetch -------------------------------------------------------------
fetch_one() { # dir ext-list url...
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
	fetch_one "$FD" "tar.gz tar.xz" \
		"https://github.com/libffi/libffi/releases/download/v$LIBFFI_VER/$FD.tar.gz"
	fetch_one "$PD" "tar.gz tar.xz" \
		"https://github.com/PCRE2Project/pcre2/releases/download/pcre2-$PCRE2_VER/$PD.tar.gz"
	fetch_one "$GD" "tar.xz tar.gz" \
		"https://download.gnome.org/sources/glib/${GLIB_VER%.*}/$GD.tar.xz"
	[ -f "$SRC/$FD/configure" ] || die "$FD has no configure"
	[ -f "$SRC/$PD/configure" ] || die "$PD has no configure"
	[ -f "$SRC/$GD/meson.build" ] || die "$GD has no meson.build"
	teach_triplet "$SRC/$FD"
	teach_triplet "$SRC/$PD"
	# already in place (the reverse applies) or applied now, never half
	pf=$PATCHES/$GD-prismos.patch
	if [ -f "$pf" ]; then
		if patch -d "$SRC/$GD" -p1 -R --dry-run -f < "$pf" >/dev/null 2>&1; then
			say fetch "$GD: prismos patch already in place"
		else
			patch -d "$SRC/$GD" -p1 -N --no-backup-if-mismatch < "$pf" >/dev/null \
				|| die "$GD: the prismos patch does not apply"
			say fetch "$GD: prismos patch applied"
		fi
	fi
	say fetch "sources ready ($FD $PD $GD), config.sub taught x86_64-prismos"
}

# ---- stage: compat ------------------------------------------------------------
# mlibc has no iconv and no gettext runtime.  Install the headers, build the
# two small shims as PIC static archives (so they can be linked into DSOs),
# and install the .pc files GLib looks up with dependency('iconv') and
# dependency('intl').
do_compat() {
	need_toolchain
	mkdir -p "$SYSROOT/usr/include" "$SYSROOT/usr/lib/pkgconfig" "$WORK/compat"
	cp "$PORT/compat/include/iconv.h" "$PORT/compat/include/libintl.h" \
		"$SYSROOT/usr/include/"
	cp "$PORT/compat/pc/iconv.pc" "$PORT/compat/pc/intl.pc" \
		"$SYSROOT/usr/lib/pkgconfig/"
	export PRISM_PREFIX=$PREFIX PRISM_PORTSYS=$SYSROOT
	say compat "compiling iconv + libintl shims"
	"$DYNCC" -O2 -fPIC -I"$PORT/compat/include" \
		-c "$PORT/compat/iconv.c" -o "$WORK/compat/iconv.o" \
		|| die "iconv.c does not compile"
	"$DYNCC" -O2 -fPIC -I"$PORT/compat/include" \
		-c "$PORT/compat/intl.c" -o "$WORK/compat/intl.o" \
		|| die "intl.c does not compile"
	rm -f "$SYSROOT/usr/lib/libiconv.a" "$SYSROOT/usr/lib/libintl.a"
	"$PREFIX/bin/x86_64-prismos-ar" rcs "$SYSROOT/usr/lib/libiconv.a" "$WORK/compat/iconv.o"
	"$PREFIX/bin/x86_64-prismos-ar" rcs "$SYSROOT/usr/lib/libintl.a" "$WORK/compat/intl.o"
	# remove the libtool .la files some library might have left
	find "$SYSROOT/usr/lib" -maxdepth 1 -name '*.la' -exec rm -f {} + 2>/dev/null || true
	say compat "iconv.h, libintl.h, libiconv.a, libintl.a, iconv.pc, intl.pc -> $SYSROOT"
}

# ---- stage: libffi ------------------------------------------------------------
# autotools, out of tree: copy the release into $WORK/libffi, teach its
# config.sub (the tar may ship an older one), configure --host=x86_64-prismos
# --enable-shared --enable-static and install into the sysroot.
do_libffi() {
	need_toolchain
	[ -f "$SRC/$FD/configure" ] || die "no $SRC/$FD -- run stage fetch first"
	mkdir -p "$WORK"
	rm -rf "$WORK/libffi"
	cp -R "$SRC/$FD" "$WORK/libffi"
	chmod -R u+w "$WORK/libffi"
	teach_triplet "$WORK/libffi"
	sd=$WORK/libffi
	# libtool only builds shared libraries for a host_os it knows: teach
	# the generated configure the prismos* case the remaining ports get
	# from their upstream configure.
	sed -i 's/lt_prog_compiler_can_build_shared=no/lt_prog_compiler_can_build_shared=yes/g; /prismos/!s/linux\*)/linux*|prismos*)/g; /prismos/!s/linux\* |/linux* | prismos* |/g' "$sd/configure"
	build=$(sh "$(for g in "$sd/config.guess" "$sd/build-aux/config.guess"; do [ -f "$g" ] && { echo "$g"; break; }; done)")
	cd "$sd"
	extra=
	for fl in --disable-docs --disable-maintainer-mode --disable-multi-os-directory; do
		"$sd/configure" --help 2>/dev/null | grep -q -e "$fl" && extra="$extra $fl"
	done
	cross_pkgconfig
	say libffi "configure --host=x86_64-prismos --enable-shared --enable-static"
	# shellcheck disable=SC2086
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
		$extra > "$WORK/libffi-configure.log" 2>&1 \
		|| { tail -n 40 "$WORK/libffi-configure.log" >&2; die "libffi configure failed (log: $WORK/libffi-configure.log, config.log in $sd)"; }
	say libffi "make -j$JOBS"
	make -j"$JOBS" > "$WORK/libffi-build.log" 2>&1 \
		|| { tail -n 40 "$WORK/libffi-build.log" >&2; die "libffi build failed (log: $WORK/libffi-build.log)"; }
	make install DESTDIR="$SYSROOT" > "$WORK/libffi-install.log" 2>&1 \
		|| { tail -n 30 "$WORK/libffi-install.log" >&2; die "libffi install failed (log: $WORK/libffi-install.log)"; }
	find "$SYSROOT/usr/lib" -name '*.la' -exec rm -f {} + 2>/dev/null || true
	say libffi "$FD -> $SYSROOT"
}

# ---- stage: pcre2 -------------------------------------------------------------
# autotools, out of tree.  Only the 8-bit library (libpcre2-8 + the POSIX
# wrapper) is built, without JIT (sljit would need writable+executable
# mappings the kernel may refuse); tools are not installed into the target.
do_pcre2() {
	need_toolchain
	[ -f "$SRC/$PD/configure" ] || die "no $SRC/$PD -- run stage fetch first"
	mkdir -p "$WORK"
	rm -rf "$WORK/pcre2"
	cp -R "$SRC/$PD" "$WORK/pcre2"
	chmod -R u+w "$WORK/pcre2"
	teach_triplet "$WORK/pcre2"
	sd=$WORK/pcre2
	sed -i 's/lt_prog_compiler_can_build_shared=no/lt_prog_compiler_can_build_shared=yes/g; /prismos/!s/linux\*)/linux*|prismos*)/g; /prismos/!s/linux\* |/linux* | prismos* |/g' "$sd/configure"
	build=$(sh "$(for g in "$sd/config.guess" "$sd/build-aux/config.guess"; do [ -f "$g" ] && { echo "$g"; break; }; done)")
	cd "$sd"
	cross_pkgconfig
	say pcre2 "configure --host=x86_64-prismos --enable-pcre2-8 only"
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
		--disable-pcre2-16 --disable-pcre2-32 --disable-jit \
		--disable-pcre2grep-jit --disable-pcre2grep-libz \
		--disable-pcre2grep-libbz2 --disable-pcre2test-libedit \
		--disable-pcre2test-libreadline \
		> "$WORK/pcre2-configure.log" 2>&1 \
		|| { tail -n 40 "$WORK/pcre2-configure.log" >&2; die "pcre2 configure failed (log: $WORK/pcre2-configure.log, config.log in $sd)"; }
	say pcre2 "make -j$JOBS"
	make -j"$JOBS" > "$WORK/pcre2-build.log" 2>&1 \
		|| { tail -n 40 "$WORK/pcre2-build.log" >&2; die "pcre2 build failed (log: $WORK/pcre2-build.log)"; }
	say pcre2 "install libraries, headers, pkg-config files"
	make install-libLTLIBRARIES install-includeHEADERS \
		install-nodist_includeHEADERS install-pkgconfigDATA \
		DESTDIR="$SYSROOT" > "$WORK/pcre2-install.log" 2>&1 \
		|| { tail -n 30 "$WORK/pcre2-install.log" >&2; die "pcre2 install failed (log: $WORK/pcre2-install.log)"; }
	find "$SYSROOT/usr/lib" -name '*.la' -exec rm -f {} + 2>/dev/null || true
	say pcre2 "$PD -> $SYSROOT"
}

# ---- stage: glib --------------------------------------------------------------
# Meson cross build (same cross file recipe as ports/xfont's freetype) with
# every optional dependency off and default_library=both.  gvdb is the
# in-tree subproject.  Iconv/intl come from the compat stage (the .pc files
# are found in the sysroot), libffi/pcre2/zlib from the sysroot.
do_glib() {
	need_toolchain
	command -v meson >/dev/null || die "no meson on the host (need >= 1.2 for glib 2.82)"
	command -v ninja >/dev/null || die "no ninja on the host"
	[ -f "$SRC/$GD/meson.build" ] || die "no $SRC/$GD -- run stage fetch first"
	for l in libffi.a libpcre2-8.a libz.a libiconv.a libintl.a; do
		[ -f "$SYSROOT/usr/lib/$l" ] || die "glib needs $l in $SYSROOT -- run compat, libffi, pcre2 and \`make xfont\` first"
	done
	mkdir -p "$WORK"
	cross_pkgconfig
	nm=$PREFIX/bin/x86_64-prismos-nm
	{
		echo "[binaries]"
		echo "c = '$DYNCC'"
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
		# declared by mlibc, but stubs: fallocate() always fails and the
		# kernel has no inotify (GLib polls files instead)
		echo "has_function_fallocate = false"
		echo "has_function_inotify_init1 = false"
		echo "pkg_config_libdir = ['$SYSROOT/usr/lib/pkgconfig', '$SYSROOT/usr/share/pkgconfig']"
		echo "c_args = ['-I$SYSROOT/usr/include']"
		echo "c_link_args = ['-L$SYSROOT/usr/lib']"
	} > "$WORK/glib-cross.txt"

	rm -rf "$WORK/glib-build"
	say glib "meson setup (cross, prefix /usr, shared+static, no optional deps)"
	meson setup "$WORK/glib-build" "$SRC/$GD" --cross-file "$WORK/glib-cross.txt" \
		--prefix=/usr --libdir=lib --buildtype=release \
		-Ddefault_library=both \
		-Dtests=false -Dinstalled_tests=false \
		-Dintrospection=disabled -Dman-pages=disabled \
		-Ddocumentation=false -Dgtk_doc=false \
		-Dlibmount=disabled -Dselinux=disabled -Dxattr=false \
		-Ddtrace=disabled -Dsystemtap=disabled -Dsysprof=disabled \
		-Dlibelf=disabled -Dnls=disabled -Doss_fuzz=disabled \
		> "$WORK/glib-setup.log" 2>&1 \
		|| { tail -n 60 "$WORK/glib-setup.log" >&2; die "glib meson setup failed (log: $WORK/glib-setup.log; $WORK/glib-build/meson-logs/meson-log.txt)"; }
	say glib "ninja -j$JOBS"
	ninja -C "$WORK/glib-build" -j"$JOBS" > "$WORK/glib-build.log" 2>&1 \
		|| { tail -n 60 "$WORK/glib-build.log" >&2; die "glib build failed (log: $WORK/glib-build.log)"; }
	mkdir -p "$SYSROOT"
	DESTDIR="$SYSROOT" meson install -C "$WORK/glib-build" --no-rebuild \
		> "$WORK/glib-install.log" 2>&1 \
		|| { tail -n 40 "$WORK/glib-install.log" >&2; die "glib install failed (log: $WORK/glib-install.log)"; }
	say glib "$GD -> $SYSROOT"
}

# ---- stage: verify ------------------------------------------------------------
do_verify() {
	need_toolchain
	cross_pkgconfig
	command -v pkg-config >/dev/null || die "verify: no pkg-config on the host"

	for h in iconv.h libintl.h ffi.h pcre2.h glib.h \
		 glib/gstdio.h gobject/gobject.h gio/gio.h gmodule.h; do
		[ -f "$SYSROOT/usr/include/$h" ] \
			|| [ -f "$SYSROOT/usr/include/glib-2.0/$h" ] \
			|| die "verify: $SYSROOT/usr/include/$h is missing"
	done
	for l in libiconv.a libintl.a libffi.a libffi.so libpcre2-8.a \
		 libpcre2-8.so libglib-2.0.a libglib-2.0.so libgobject-2.0.so \
		 libgio-2.0.so libgmodule-2.0.so libgthread-2.0.so; do
		[ -e "$SYSROOT/usr/lib/$l" ] || die "verify: $SYSROOT/usr/lib/$l is missing"
	done
	say verify "headers and libraries are in the sysroot"

	for mod in "iconv 1.17" "intl 0.22.5" "libffi 3.4.7" \
		   "libpcre2-8 10.45" "glib-2.0 2.82.4" \
		   "gobject-2.0 2.82.4" "gio-2.0 2.82.4" \
		   "gmodule-2.0 2.82.4" "gthread-2.0 2.82.4"; do
		set -- $mod
		v=$(pkg-config --modversion "$1") \
			|| die "verify: pkg-config cannot resolve $1 in $SYSROOT"
		[ "$v" = "$2" ] || die "verify: $1.pc says $v, expected $2"
		say verify "pkg-config $1 $v"
	done
	# the static closure the GTK/XFCE link lines ask for must resolve
	for mod in "glib-2.0 -" "gobject-2.0 -" "gio-2.0 -" \
		   "gmodule-2.0 -" "gthread-2.0 -"; do
		set -- $mod
		pkg-config --static --libs "$1" > "$WORK/$1.libs" 2>/dev/null \
			|| die "verify: pkg-config --static --libs $1 fails"
	done
	say verify "static closure resolves: glib-2.0 $(tr '\n' ' ' < "$WORK/glib-2.0.libs")"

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
	chk libiconv.a iconv_open iconv iconv_close
	chk libintl.a gettext dgettext ngettext textdomain bindtextdomain \
		bind_textdomain_codeset
	chk libffi.a ffi_call ffi_prep_cif ffi_closure_alloc
	chk libpcre2-8.a pcre2_compile_8 pcre2_match_8 pcre2_match_data_create_8
	chk libglib-2.0.a g_malloc g_strdup g_hash_table_new g_main_loop_run \
		g_spawn_sync g_convert g_get_charset
	chk libgobject-2.0.a g_type_init g_object_new g_signal_connect_data
	chk libgio-2.0.a g_file_new_for_path g_file_get_path g_socket_new
	chk libgmodule-2.0.a g_module_open g_module_symbol
	say verify "exported symbols checked in all archives"
}

# ---- stage: test --------------------------------------------------------------
# glibtest, a dynamic PIE linked against the four sysroot DSOs (the server's
# prism-dyncc link recipe, choosing the .so files explicitly because the
# driver otherwise resolves archives first).  It is a smoke test of the whole
# stack (GLib strings/hash/IO, GObject, GIO, GModule) and also exercises the
# shared libraries' DT_NEEDED closure: image.mk copies sysroot/usr/lib/*.so*
# into the root when WITH_XORG=1.  Copy build/glib-out/glibtest into the
# image and run it under QEMU; it prints `glibtest: N/N checks passed`.
do_test() {
	need_toolchain
	cross_pkgconfig
	for l in libglib-2.0.so libgobject-2.0.so libgio-2.0.so libgmodule-2.0.so; do
		[ -e "$SYSROOT/usr/lib/$l" ] || die "no $l in $SYSROOT -- run the other stages first"
	done
	mkdir -p "$OUT"
	cflags=$(pkg-config --cflags glib-2.0 gobject-2.0 gio-2.0 gmodule-2.0)
	# shellcheck disable=SC2086
	"$CC" -O2 -Wall $cflags \
		-c "$PORT/glibtest/glibtest.c" -o "$OUT/glibtest.o" \
		|| die "glibtest.c does not compile against the installed headers"
	"$DYNCC" -o "$OUT/glibtest" "$OUT/glibtest.o" \
		"$SYSROOT/usr/lib/libglib-2.0.so" \
		"$SYSROOT/usr/lib/libgobject-2.0.so" \
		"$SYSROOT/usr/lib/libgmodule-2.0.so" \
		"$SYSROOT/usr/lib/libgio-2.0.so" \
		|| die "glibtest does not link against the GLib shared libraries"
	"$PREFIX/bin/x86_64-prismos-strip" "$OUT/glibtest"
	say test "$OUT/glibtest ($(wc -c < "$OUT/glibtest") bytes, dynamic PIE) -- copy it into the image and run it"
}

case "$STAGE" in
	all)      do_fetch; do_compat; do_libffi; do_pcre2; do_glib; do_verify; do_test ;;
	fetch)    do_fetch ;;
	compat)   do_compat ;;
	libffi)   do_libffi ;;
	pcre2)    do_pcre2 ;;
	glib)     do_glib ;;
	verify)   do_verify ;;
	test)     do_test ;;
	*) echo "unknown stage: $STAGE (try: list)" >&2; exit 2 ;;
esac
