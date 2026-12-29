#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# The input libraries of the Xorg port, step 9a of docs/XORG.md section 3
# (the xf86-input-evdev driver itself is a later stage of this port):
#
#   libevdev  1.13.6   the evdev abstraction xf86-input-evdev reads its
#                      devices through (EVIOCG* ioctls, SYN_DROPPED
#                      resync, grab)
#   mtdev     1.1.7    the multitouch protocol translator the driver
#                      links unconditionally (its configure requires
#                      mtdev); PrismOS has no multitouch device, the
#                      library is inert there but the symbol must exist
#
# Both cross-build for x86_64-prismos through ports/libdrm/prism-cc and
# install into the shared port sysroot (build/xorg-native/sysroot), next
# to libdrm / pixman / xfont2.  BOTH models (static archive and DSO with
# SONAME libevdev.so.2 / libmtdev.so.1): the future evdev_drv.so links
# the DSOs by DT_NEEDED the way modesetting_drv.so links libdrm.so.2,
# and evdevtest links the archives here.  Nothing goes into the image
# (the image step comes with the driver, mk/image.mk's WITH_XORG block).
#
#   libevdev  meson, like ports/pixman.  Its meson.build picks the
#             bundled kernel headers by host_machine.system()
#             (include/linux/<system>/input.h) to generate
#             event-names.h, so the prismos patch
#             (patches/libevdev-1.13.6-prismos.patch) falls back to the
#             linux tree -- the wire format the kernel speaks
#             (sys/kern/src/input/mod.rs).  Tests, tools and docs off.
#   mtdev     autotools, like ports/xfont's libXfont2: --host taught
#             the x86_64-prismos triplet, libtool through prism-cc.
#             Its test programs are built by `make` and the one
#             installed binary (mtdev-test) is removed after install.
#             At run time mtdev only ever ioctls EVIOCGBIT(EV_ABS)
#             (0 on PrismOS) and skips every EVIOCGABS/EVIOCGMTSLOTS
#             query, so mtdev_open succeeds inertly on event0/event1.
#
# Stage `test` builds build/xinput-out/evdevtest (static PIE against
# the two archives): it opens one /dev/input/eventN through libevdev,
# grabs it, feeds events through mtdev and counts them.  Run it in the
# image (see tests/xinput_test.py, which drives it under QEMU with
# monitor sendkey / mouse_move): it prints
# `evdevtest: N/N checks passed`.
#
# Usage:
#   sh usr/ports/xinput/build.sh            # every stage, in order
#   sh usr/ports/xinput/build.sh stage <name>
#   sh usr/ports/xinput/build.sh list
#
# Environment / flags:
#   --prefix <dir>    toolchain prefix (default build/toolchain/usr)
#   --src <dir>       sources directory (default build/xorg-src)
#   --sysroot <dir>   install root (default build/xorg-native/sysroot)
#   --jobs <n>        parallel jobs (default nproc, capped at 8)
#   LIBEVDEV_VER      default 1.13.6 (the patch is per version)
#   MTDEV_VER         default 1.1.7
#   LIBEVDEV_MIRROR   default https://www.freedesktop.org/software/libevdev
#   MTDEV_MIRROR      default https://bitmath.se/org/code/mtdev
#
# Requirements: whatever `make mlibc` needed, plus meson >= 0.59 +
# ninja (libevdev), pkg-config, curl, tar (+ xz / gzip), patch.  A
# tarball already in the sources directory is used as it is (offline).
set -e

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
PREFIX=$REPO/build/toolchain/usr
SYSROOT_T=$PREFIX/x86_64-prismos
SRC=$REPO/build/xorg-src
SYSROOT=$REPO/build/xorg-native/sysroot
WORK=$REPO/build/xinput-native
OUT=$REPO/build/xinput-out
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8
LIBEVDEV_VER=${LIBEVDEV_VER:-1.13.6}
MTDEV_VER=${MTDEV_VER:-1.1.7}
LIBEVDEV_MIRROR=${LIBEVDEV_MIRROR:-https://www.freedesktop.org/software/libevdev}
MTDEV_MIRROR=${MTDEV_MIRROR:-https://bitmath.se/org/code/mtdev}
STAGE=all

while [ $# -gt 0 ]; do
	case "$1" in
	--prefix)  PREFIX=$2; SYSROOT_T=$2/x86_64-prismos; shift 2 ;;
	--src)     SRC=$2; shift 2 ;;
	--sysroot) SYSROOT=$2; shift 2 ;;
	--jobs)    JOBS=$2; shift 2 ;;
	stage)     STAGE=$2; shift 2 ;;
	list)      echo "fetch libevdev mtdev verify test"; exit 0 ;;
	*) echo "usage: $0 [--prefix dir] [--src dir] [--sysroot dir] [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
	esac
done

PORT=$REPO/usr/ports/xinput
CC=$REPO/usr/ports/libdrm/prism-cc
ED=libevdev-$LIBEVDEV_VER
MD=mtdev-$MTDEV_VER
say() { printf '[xinput/%s] %s\n' "$1" "$2"; }
die() { echo "ports/xinput: $*" >&2; exit 1; }

# fetch_tar file url [url ...] -- same discipline as ports/libdrm.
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

# opt_type optfile name -- type of a meson option (pixman's helper).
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

cross_pkgconfig() {
	unset PKG_CONFIG_PATH
	export PKG_CONFIG_SYSROOT_DIR=$SYSROOT
	export PKG_CONFIG_LIBDIR=$SYSROOT/usr/lib/pkgconfig:$SYSROOT/usr/share/pkgconfig
}

# teach_triplet dir -- config.sub learns the prismos OS word (the sed
# of ports/xfont / ports/xkbcvtfile, anchored on `serenity*`).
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

# cfg_has configure flag -- true if `configure --help` lists the flag.
cfg_has() { # configure flag
	"$1" --help 2>/dev/null | grep -q -e "$2"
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
	command -v patch >/dev/null || die "no patch on the host"
	mkdir -p "$SRC"
	fetch_one "$ED" "tar.xz tar.gz" "$LIBEVDEV_MIRROR/$ED.tar.xz"
	fetch_one "$MD" "tar.gz tar.bz2 tar.xz" \
		"$MTDEV_MIRROR/$MD.tar.gz" "$MTDEV_MIRROR/$MD.tar.bz2"
	[ -f "$SRC/$ED/meson.build" ] || die "$ED has no meson.build (libevdev before 1.13 is autotools)"
	[ -f "$SRC/$MD/configure" ] || die "$MD has no configure -- use a release tarball, not a git checkout"
	teach_triplet "$SRC/$MD"

	p=$PORT/patches/$ED-prismos.patch
	[ -f "$p" ] || die "no $p -- the patch is per version, port it for $LIBEVDEV_VER"
	if grep -q 'evdev_os' "$SRC/$ED/meson.build"; then
		say fetch "$ED: prismos patch already in place"
	else
		patch -d "$SRC/$ED" -p1 --no-backup-if-mismatch < "$p" >/dev/null \
			|| die "$ED: the prismos patch does not apply (the tree may carry an older revision -- re-extract it)"
		say fetch "$ED: prismos patch applied"
	fi
	for d in "$ED" "$MD"; do
		f=$(cd "$SRC" && find_tar "$d" tar.xz tar.gz tar.bz2)
		[ -n "$f" ] && say fetch "$f sha256 $(sha256sum "$SRC/$f" | cut -d' ' -f1)"
	done
	say fetch "sources ready ($ED, $MD), mtdev config.sub taught x86_64-prismos"
}

# ---- stage: libevdev ------------------------------------------------------------
# Meson cross build, the pixman cross file.  Both libraries (-Ddefault_library
# =both): libevdev.a for evdevtest, libevdev.so.2 for the driver's DT_NEEDED.
do_libevdev() {
	need_toolchain
	command -v meson >/dev/null || die "no meson on the host (pip install meson; >= 0.59)"
	command -v ninja >/dev/null || die "no ninja on the host"
	[ -f "$SRC/$ED/meson.build" ] || die "no $SRC/$ED -- run stage fetch first"
	grep -q 'evdev_os' "$SRC/$ED/meson.build" || die "$ED is not patched -- run stage fetch first"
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
		echo "pkg_config_libdir = ['$SYSROOT/usr/lib/pkgconfig', '$SYSROOT/usr/share/pkgconfig']"
	} > "$WORK/libevdev-cross.txt"

	optfile=
	for o in meson.options meson_options.txt; do
		[ -f "$SRC/$ED/$o" ] && { optfile=$SRC/$ED/$o; break; }
	done
	[ -n "$optfile" ] || die "$ED has no meson options file"
	opts=
	for k in tests tools documentation; do
		t=$(opt_type "$optfile" "$k")
		case "$t" in
		feature) opts="$opts -D$k=disabled" ;;
		boolean) opts="$opts -D$k=false" ;;
		'')      say libevdev "option '$k' is not in $ED -- skipped" ;;
		*)       say libevdev "option '$k' has type '$t' -- left alone" ;;
		esac
	done

	say libevdev "meson setup (cross, prefix /usr, both libraries, tests/tools/docs off)"
	rm -rf "$WORK/libevdev-build"
	# shellcheck disable=SC2086
	meson setup "$WORK/libevdev-build" "$SRC/$ED" --cross-file "$WORK/libevdev-cross.txt" \
		--prefix=/usr --libdir=lib --buildtype=release \
		-Ddefault_library=both -Db_lundef=false $opts \
		> "$WORK/libevdev-setup.log" 2>&1 \
		|| { tail -n 40 "$WORK/libevdev-setup.log" >&2; die "libevdev meson setup failed (log: $WORK/libevdev-setup.log; $WORK/libevdev-build/meson-logs/meson-log.txt)"; }
	say libevdev "ninja -j$JOBS"
	ninja -C "$WORK/libevdev-build" -j"$JOBS" > "$WORK/libevdev-build.log" 2>&1 \
		|| { tail -n 40 "$WORK/libevdev-build.log" >&2; die "libevdev build failed (log: $WORK/libevdev-build.log)"; }
	mkdir -p "$SYSROOT"
	DESTDIR="$SYSROOT" meson install -C "$WORK/libevdev-build" --no-rebuild \
		> "$WORK/libevdev-install.log" 2>&1 \
		|| { tail -n 30 "$WORK/libevdev-install.log" >&2; die "libevdev install failed (log: $WORK/libevdev-install.log)"; }
	find "$SYSROOT/usr/lib" -name '*.la' -exec rm -f {} + 2>/dev/null || true
	say libevdev "$ED -> $SYSROOT"
}

# ---- stage: mtdev ---------------------------------------------------------------
# Autotools, the xfont recipe.  Shared and static (the configure's
# default): libmtdev.so.1 for the driver, libmtdev.a for evdevtest.
do_mtdev() {
	need_toolchain
	cross_pkgconfig
	[ -f "$SRC/$MD/configure" ] || die "no $SRC/$MD -- run stage fetch first"
	command -v pkg-config >/dev/null || die "no pkg-config on the host"
	teach_triplet "$SRC/$MD"
	# Teach the bundled libtool in configure / aclocal.m4 about the PrismOS
	# triplet, like ports/xfont does for libXfont2.  The guard keeps the
	# substitution idempotent on the already patched source tree.
	for f in "$SRC/$MD/configure" "$SRC/$MD/aclocal.m4"; do
		[ -f "$f" ] || continue
		sed -i '/prismos/!s/linux\*)/linux*|prismos*)/g; /prismos/!s/linux\* |/linux* | prismos* |/g' "$f"
	done
	# Keep the generated build files newer than the patched m4/configure so
	# make does not try to run the host's automake (not installed here).
	touch "$SRC/$MD/aclocal.m4" "$SRC/$MD/configure" "$SRC/$MD/Makefile.in"
	mkdir -p "$WORK"
	rm -rf "$WORK/mtdev"
	mkdir -p "$WORK/mtdev"

	sd=$SRC/$MD
	extra=
	for fl in --disable-dependency-tracking --disable-nls --disable-rpath \
		  --disable-docs --without-xmlto --without-doxygen \
		  --disable-selective-werror; do
		cfg_has "$sd/configure" "$fl" && extra="$extra $fl"
	done

	say mtdev "configure --host=x86_64-prismos (shared + static)"
	BUILD=$(sh "$REPO/usr/ports/toolchain/guess.sh" "$(for g in "$sd/config.guess" "$sd/config-aux/config.guess"; do [ -f "$g" ] && { echo "$g"; break; }; done)")
	# shellcheck disable=SC2086
	(cd "$WORK/mtdev" && env CC="$CC" \
	    AR="$PREFIX/bin/x86_64-prismos-ar" \
	    RANLIB="$PREFIX/bin/x86_64-prismos-ranlib" \
	    NM="$PREFIX/bin/x86_64-prismos-nm" \
	    STRIP="$PREFIX/bin/x86_64-prismos-strip" \
	    CFLAGS="-O2" \
	    CPPFLAGS="-I$SYSROOT/usr/include" \
	    LDFLAGS="-L$SYSROOT/usr/lib" \
	    PKG_CONFIG=pkg-config \
	"$sd/configure" \
		--build="$BUILD" --host=x86_64-prismos --prefix=/usr \
		--enable-static --enable-shared \
		$extra) \
		> "$WORK/mtdev-configure.log" 2>&1 \
		|| { tail -n 40 "$WORK/mtdev-configure.log" >&2; die "mtdev configure failed (log: $WORK/mtdev-configure.log, config.log in $WORK/mtdev)"; }
	say mtdev "make -j$JOBS"
	# The test programs are host-side checks the port does not ship and they
	# link against the shared libmtdev, so build/install only src.
	make -C "$WORK/mtdev" -j"$JOBS" SUBDIRS=src > "$WORK/mtdev-build.log" 2>&1 \
		|| { tail -n 40 "$WORK/mtdev-build.log" >&2; die "mtdev build failed (log: $WORK/mtdev-build.log)"; }
	mkdir -p "$SYSROOT"
	make -C "$WORK/mtdev" install DESTDIR="$SYSROOT" SUBDIRS=src > "$WORK/mtdev-install.log" 2>&1 \
		|| { tail -n 30 "$WORK/mtdev-install.log" >&2; die "mtdev install failed (log: $WORK/mtdev-install.log)"; }
	# the test programs are build-time tools, not sysroot content
	rm -f "$SYSROOT/usr/bin/mtdev-test"
	find "$SYSROOT/usr/lib" -name '*.la' -exec rm -f {} + 2>/dev/null || true
	say mtdev "$MD -> $SYSROOT"
}

# ---- stage: verify --------------------------------------------------------------
do_verify() {
	need_toolchain
	cross_pkgconfig
	command -v pkg-config >/dev/null || die "verify: no pkg-config on the host"
	re=$PREFIX/bin/x86_64-prismos-readelf
	[ -x "$re" ] || die "no $re"
	for h in libevdev-1.0/libevdev/libevdev.h libevdev-1.0/libevdev/libevdev-uinput.h \
		 mtdev.h mtdev-mapping.h mtdev-plumbing.h; do
		[ -f "$SYSROOT/usr/include/$h" ] || die "verify: $SYSROOT/usr/include/$h is missing -- run the libevdev/mtdev stages first"
	done
	say verify "headers in the sysroot"

	for pc in "libevdev $LIBEVDEV_VER" "mtdev $MTDEV_VER"; do
		set -- $pc
		v=$(pkg-config --modversion "$1") || die "verify: pkg-config cannot resolve $1 in $SYSROOT"
		[ "$v" = "$2" ] || die "verify: $1.pc says $v, expected $2"
		say verify "pkg-config $1 $v ($(pkg-config --libs $1))"
	done
	pkg-config --atleast-version=0.4 libevdev \
		|| die "verify: libevdev is older than the 0.4 xf86-input-evdev needs"

	nm=$PREFIX/bin/x86_64-prismos-nm
	[ -x "$nm" ] || nm=nm
	mkdir -p "$WORK"
	chk() { # archive symbol...
		a=$1; shift
		"$nm" -g --defined-only "$SYSROOT/usr/lib/$a" 2>/dev/null \
			| awk '$2 ~ /^[TtDdBbRr]$/ { print $3 }' | sort -u > "$WORK/defined.txt"
		for s in "$@"; do
			grep -qx "$s" "$WORK/defined.txt" \
				|| die "verify: $a does not define $s"
		done
	}
	chk libevdev.a libevdev_new_from_fd libevdev_next_event libevdev_grab \
	    libevdev_has_event_type libevdev_get_name libevdev_free
	chk libmtdev.a mtdev_new_open mtdev_open mtdev_put_event mtdev_get_event \
	    mtdev_empty mtdev_close_delete
	say verify "libevdev.a and libmtdev.a define the driver entry points"

	for spec in "libevdev.so.2 libevdev.so" "libmtdev.so.1 libmtdev.so"; do
		set -- $spec
		so=$(ls "$SYSROOT/usr/lib/$1".* 2>/dev/null | head -n 1)
		[ -n "$so" ] && [ -f "$so" ] || die "verify: no $1.* DSO in $SYSROOT/usr/lib (both libraries expected)"
		"$re" -dW "$so" | grep -q "SONAME.*\[$1\]\$" \
			|| die "verify: $so has no SONAME $1"
		"$re" -dW "$so" | grep -q 'NEEDED.*libc\.so' \
			|| die "verify: $so does not record DT_NEEDED libc.so (the rtld would not find its libc symbols)"
		"$re" -dW "$so" | grep -q TEXTREL \
			&& die "verify: $so has text relocations"
		say verify "$(basename "$so"): SONAME $1, DT_NEEDED libc.so, no TEXTREL"
	done
}

# ---- stage: test ----------------------------------------------------------------
# evdevtest against the installed archives: the link is the closure
# check (every libc symbol both libraries use answered by libc.a) and
# the program is the in-guest proof (tests/xinput_test.py).
do_test() {
	need_toolchain
	for l in libevdev.a libmtdev.a; do
		[ -f "$SYSROOT/usr/lib/$l" ] || die "no $l in $SYSROOT -- run the libevdev/mtdev stages first"
	done
	mkdir -p "$OUT"
	"$CC" -O2 -Wall -I"$SYSROOT/usr/include" -I"$SYSROOT/usr/include/libevdev-1.0" \
		-c "$PORT/evdevtest/evdevtest.c" -o "$OUT/evdevtest.o" \
		|| die "evdevtest.c does not compile against the installed headers"
	lm=
	[ -f "$SYSROOT_T/usr/lib/libm.a" ] && lm=-lm
	"$CC" -o "$OUT/evdevtest" "$OUT/evdevtest.o" \
		-L"$SYSROOT/usr/lib" -levdev -lmtdev $lm \
		|| die "evdevtest does not link against libevdev.a + libmtdev.a + libc.a"
	"$PREFIX/bin/x86_64-prismos-strip" "$OUT/evdevtest"
	size=$(wc -c < "$OUT/evdevtest")
	[ "$size" -lt 4194304 ] || die "evdevtest is $size bytes, over the kernel's 4 MiB whole-file read"
	say test "$OUT/evdevtest ($size bytes, static PIE) -- run under PrismOS with tests/xinput_test.py"
}

case "$STAGE" in
	all)      do_fetch; do_libevdev; do_mtdev; do_verify; do_test ;;
	fetch)    do_fetch ;;
	libevdev) do_libevdev ;;
	mtdev)    do_mtdev ;;
	verify)   do_verify ;;
	test)     do_test ;;
	*) echo "unknown stage: $STAGE (try: list)" >&2; exit 2 ;;
esac
