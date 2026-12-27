#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# Meson and Ninja for PrismOS, to build mlibc there.  Ninja is a C++ program on
# the shared libraries; Meson is Python as it comes, but for one import.  They
# go into the dev image (devroot.sh).
#
# Usage:
#   sh usr/ports/meson/build.sh [--jobs n] [stage <name>|list]
#
# Requirements: `make mlibc` and the C++ runtime; curl, tar, sha256sum.
set -e

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
PREFIX=$REPO/build/toolchain/usr
L=$PREFIX/x86_64-prismos
SRC=$REPO/build/toolchain-src
WORK=$REPO/build/meson-native
OUT=$REPO/build/meson-out
T=$PREFIX/bin/x86_64-prismos
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8
NINJA=ninja-1.13.2
MESON=meson-1.13.1
PYDIR=usr/lib/python3.14/site-packages
STAGE=all

while [ $# -gt 0 ]; do
	case "$1" in
	--jobs) JOBS=$2; shift 2 ;;
	stage)  STAGE=$2; shift 2 ;;
	list)   echo "fetch ninja stage verify"; exit 0 ;;
	*) echo "usage: $0 [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
	esac
done

say() { printf '[meson/%s] %s\n' "$1" "$2"; }
die() { echo "usr/ports/meson: $1" >&2; exit 1; }

[ -x "$T-g++" ] || die "no toolchain -- run \`make mlibc\` first"

fetch() { # file url sha256
	if [ ! -f "$SRC/$1" ] || [ "$(sha256sum "$SRC/$1" | cut -d' ' -f1)" != "$3" ]; then
		say fetch "$1"
		curl -sS -fL --retry 3 -o "$SRC/$1.part" "$2" || { rm -f "$SRC/$1.part"; die "$1: the download failed"; }
		[ "$(sha256sum "$SRC/$1.part" | cut -d' ' -f1)" = "$3" ] || { rm -f "$SRC/$1.part"; die "$1: its SHA-256 is not $3"; }
		mv "$SRC/$1.part" "$SRC/$1"
	fi
	[ -d "$SRC/${1%.tar.*}" ] || tar xf "$SRC/$1" -C "$SRC"
}

do_fetch() {
	mkdir -p "$SRC"
	fetch $NINJA.tar.gz https://github.com/ninja-build/ninja/archive/refs/tags/v${NINJA#*-}.tar.gz \
		974d6b2f4eeefa25625d34da3cb36bdcebe7fbce40f4c16ac0835fd1c0cbae17
	fetch $MESON.tar.gz https://github.com/mesonbuild/meson/releases/download/${MESON#*-}/$MESON.tar.gz \
		5d9174368bcbd90902a8283311ac28f8d8a4aca7e0a01a8da4d547917add3cf2
}

# Its own build wants CMake or a Python run of the result: the POSIX sources of
# its CMakeLists.txt, compiled here.
do_ninja() {
	rm -rf "$WORK"; mkdir -p "$WORK"
	say ninja "compile, -j$JOBS"
	for f in build_log build clean clparser debug_flags depfile_parser deps_log disk_interface dyndep \
		 dyndep_parser edit_distance elide_middle eval_env graph graphviz jobserver jobserver-posix json \
		 lexer line_printer manifest_parser metrics missing_deps ninja parser real_command_runner state \
		 status_printer string_piece_util subprocess-posix util version; do echo $f; done |
		xargs -P "$JOBS" -I{} "$T-g++" -std=c++17 -O2 -fPIE -fno-rtti -DUSE_PPOLL \
			-c "$SRC/$NINJA/src/{}.cc" -o "$WORK/{}.o" || die "ninja: compile"
	"$T-g++" -pie -o "$WORK/ninja" "$WORK"/*.o -Wl,-rpath-link,"$L/usr/lib:$L/lib" \
		-Wl,--gc-sections,-z,now,-z,separate-code,-z,max-page-size=4096,-z,noexecstack,-z,norelro \
		|| die "ninja: link"
}

do_stage() {
	rm -rf "$OUT"; mkdir -p "$OUT/usr/bin" "$OUT/$PYDIR"
	"$T-strip" --strip-all -o "$OUT/usr/bin/ninja" "$WORK/ninja"
	chmod 755 "$OUT/usr/bin/ninja"
	cp -r "$SRC/$MESON/mesonbuild" "$OUT/$PYDIR/"
	find "$OUT/$PYDIR" -name __pycache__ -prune -exec rm -rf {} +
	# PrismOS's Python has no zlib: only a compressed download needs gzip
	w=$OUT/$PYDIR/mesonbuild/wrap/wrap.py
	sed -i -e '/^import gzip$/d' -e 's/^\( *\)return gzip\.decompress(data)$/\1import gzip\n&/' "$w"
	[ "$(grep -c '^ *import gzip$' "$w")" = 1 ] || die "meson: gzip is imported another way"
	printf '#!/usr/bin/python3\nimport sys\nfrom mesonbuild.mesonmain import main\nsys.exit(main())\n' > "$OUT/usr/bin/meson"
	chmod 755 "$OUT/usr/bin/meson"
	say stage "$OUT"
}

do_verify() {
	need=$("$T-readelf" -d "$OUT/usr/bin/ninja" | sed -n 's/.*NEEDED.*\[\(.*\)\]/\1/p' | sort | tr '\n' ' ')
	for n in $need; do
		case "$n" in libc.so|libm.so|libgcc_s.so.1|libstdc++.so.6|libpthread.so) ;; *) die "ninja needs $n" ;; esac
	done
	say verify "ok, $(du -sh "$OUT" | cut -f1), ninja needs $need"
}

case "$STAGE" in
	all)    do_fetch; do_ninja; do_stage; do_verify ;;
	fetch|ninja|stage|verify) "do_$STAGE" ;;
	*) echo "unknown stage: $STAGE (try: list)" >&2; exit 2 ;;
esac
