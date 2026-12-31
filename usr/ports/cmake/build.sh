#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# CMake for PrismOS, to build LLVM there: cmake, ctest and cpack on the shared
# libraries, everything else they need from CMake's own copies.  They go into
# the dev image.  CMake builds itself: the host's here, the dev image's own
# on PrismOS.
#
# Usage:
#   sh usr/ports/cmake/build.sh [--jobs n] [stage <name>|list]
#
# Requirements: `make mlibc` and the C++ runtime; cmake, ninja, curl, tar,
# sha256sum.
set -e

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
PORT=$REPO/usr/ports/cmake
PREFIX=$REPO/build/toolchain/usr
L=$PREFIX/x86_64-prismos
SRC=$REPO/build/toolchain-src
WORK=$REPO/build/cmake-native
OUT=$REPO/build/cmake-out
T=$PREFIX/bin/x86_64-prismos
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8
CMAKE=cmake-4.5.2
SHA=643d30d1e939eaf827a9a8c4f1ec3ff67c2f6df9f8b90dc523f2c37eb545a2a7
STAGE=all

while [ $# -gt 0 ]; do
	case "$1" in
	--jobs) JOBS=$2; shift 2 ;;
	stage)  STAGE=$2; shift 2 ;;
	list)   echo "fetch patch configure compile stage verify"; exit 0 ;;
	*) echo "usage: $0 [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
	esac
done

say() { printf '[cmake/%s] %s\n' "$1" "$2"; }
die() { echo "usr/ports/cmake: $1" >&2; exit 1; }

[ -x "$T-g++" ] || die "no toolchain -- run \`make mlibc\` first"

do_fetch() {
	mkdir -p "$SRC"
	f=$SRC/$CMAKE.tar.gz
	[ ! -f "$f" ] || [ "$(sha256sum "$f" | cut -d' ' -f1)" != $SHA ] || return 0
	say fetch "$CMAKE.tar.gz"
	curl -sS -fL --retry 3 -o "$f.part" \
		https://github.com/Kitware/CMake/releases/download/v${CMAKE#*-}/$CMAKE.tar.gz \
		|| { rm -f "$f.part"; die "the download failed"; }
	[ "$(sha256sum "$f.part" | cut -d' ' -f1)" = $SHA ] || { rm -f "$f.part"; die "its SHA-256 is not $SHA"; }
	mv "$f.part" "$f"
}

# libuv is the only part that lists its systems: PrismOS takes poll(), and
# what Cygwin reads from sysinfo() and /proc.
do_patch() {
	rm -rf "$WORK"; mkdir -p "$WORK"
	tar xf "$SRC/$CMAKE.tar.gz" -C "$WORK"
	uv=$WORK/$CMAKE/Utilities/cmlibuv
	sed -i 's/^#elif defined(__CYGWIN__) || \\$/#elif defined(__prismos__) || defined(__CYGWIN__) || \\/' "$uv/include/uv/unix.h"
	grep -q __prismos__ "$uv/include/uv/unix.h" || die "libuv: unix.h has changed"
	sed -i 's/^    defined(__GNU__)$/    defined(__GNU__) || defined(__prismos__)/' "$uv/src/unix/process.c"	# grp.h
	[ "$(grep -c __prismos__ "$uv/src/unix/process.c")" = 1 ] || die "libuv: process.c has changed"
	cat > "$WORK/uv.cmake" <<'CMAKE'
if(CMAKE_SYSTEM_NAME STREQUAL "PrismOS")
  list(APPEND uv_headers include/uv/posix.h)
  list(APPEND uv_defines _GNU_SOURCE)
  list(APPEND uv_sources
    src/unix/cygwin.c
    src/unix/no-fsevents.c
    src/unix/no-proctitle.c
    src/unix/posix-hrtime.c
    src/unix/posix-poll.c
    src/unix/procfs-exepath.c
    src/unix/sysinfo-loadavg.c
    src/unix/sysinfo-memory.c
    )
endif()

CMAKE
	sed -i -e "/^include_directories($/{
r $WORK/uv.cmake
N
}" "$uv/CMakeLists.txt"
	grep -q PrismOS "$uv/CMakeLists.txt" || die "libuv: CMakeLists.txt has changed"
	cp "$PORT/Platform/PrismOS.cmake" "$WORK/$CMAKE/Modules/Platform/"
}

do_configure() {
	# libarchive wants an iconv, which mlibc has not: the one of the glib port
	mkdir -p "$WORK/iconv"
	cp "$REPO/usr/ports/glib/compat/include/iconv.h" "$WORK/iconv/"
	"$T-gcc" -O2 -fPIE -I"$WORK/iconv" -c -o "$WORK/iconv/iconv.o" "$REPO/usr/ports/glib/compat/iconv.c"
	rm -f "$WORK/iconv/libiconv.a"
	"$T-ar" rcs "$WORK/iconv/libiconv.a" "$WORK/iconv/iconv.o"
	cat > "$WORK/toolchain.cmake" <<CMAKE
set(CMAKE_SYSTEM_NAME PrismOS)
set(CMAKE_SYSTEM_PROCESSOR x86_64)
list(APPEND CMAKE_MODULE_PATH "$PORT")
set(CMAKE_C_COMPILER $T-gcc)
set(CMAKE_CXX_COMPILER $T-g++)
set(CMAKE_AR $T-ar CACHE FILEPATH "")
set(CMAKE_RANLIB $T-ranlib CACHE FILEPATH "")
set(CMAKE_FIND_ROOT_PATH $L)
set(CMAKE_FIND_ROOT_PATH_MODE_PROGRAM NEVER)
set(CMAKE_FIND_ROOT_PATH_MODE_LIBRARY ONLY)
set(CMAKE_FIND_ROOT_PATH_MODE_INCLUDE ONLY)
set(CMAKE_FIND_ROOT_PATH_MODE_PACKAGE ONLY)
CMAKE
	rm -rf "$WORK/obj"
	# CMake asks for _XOPEN_SOURCE alone, its curl for the IFF_ names too
	say configure "$CMAKE"
	cmake -G Ninja -S "$WORK/$CMAKE" -B "$WORK/obj" \
		-DCMAKE_TOOLCHAIN_FILE="$WORK/toolchain.cmake" \
		-DCMAKE_BUILD_TYPE=Release \
		-DCMAKE_C_FLAGS="-fPIE -D_DEFAULT_SOURCE" -DCMAKE_CXX_FLAGS="-fPIE" \
		-DCMAKE_C_FLAGS_RELEASE="-O2 -DNDEBUG" -DCMAKE_CXX_FLAGS_RELEASE="-O2 -DNDEBUG" \
		-DCMAKE_EXE_LINKER_FLAGS="-pie -Wl,-rpath-link,$L/usr/lib:$L/lib -Wl,--gc-sections,-z,now,-z,separate-code,-z,max-page-size=4096,-z,noexecstack,-z,norelro" \
		-DCMAKE_INSTALL_PREFIX=/usr -DCMAKE_SKIP_RPATH=ON \
		-DCMAKE_USE_SYSTEM_LIBRARIES=OFF -DCMAKE_USE_OPENSSL=OFF \
		-DICONV_INCLUDE_DIR="$WORK/iconv" -DLIBICONV_PATH="$WORK/iconv/libiconv.a" \
		-DBUILD_TESTING=OFF -DBUILD_CursesDialog=OFF -DBUILD_QtDialog=OFF \
		-DCMake_ENABLE_DEBUGGER=OFF
}

do_compile() {
	say compile "-j$JOBS"
	ninja -C "$WORK/obj" -j "$JOBS" cmake ctest cpack
}

do_stage() {
	rm -rf "$OUT"
	V=${CMAKE#*-}
	share=$OUT/usr/share/cmake-${V%.*}
	mkdir -p "$OUT/usr/bin" "$share"
	for p in cmake ctest cpack; do
		"$T-strip" --strip-all -o "$OUT/usr/bin/$p" "$WORK/obj/bin/$p"
		chmod 755 "$OUT/usr/bin/$p"
	done
	cp -r "$WORK/$CMAKE/Modules" "$WORK/$CMAKE/Templates" "$share/"
	say stage "$OUT"
}

do_verify() {
	for p in cmake ctest cpack; do
		need=$("$T-readelf" -d "$OUT/usr/bin/$p" | sed -n 's/.*NEEDED.*\[\(.*\)\]/\1/p' | sort | tr '\n' ' ')
		for n in $need; do
			case "$n" in libc.so|libm.so|libgcc_s.so.1|libstdc++.so.6|libpthread.so) ;; *) die "$p needs $n" ;; esac
		done
	done
	say verify "ok, $(du -sh "$OUT" | cut -f1), cmake needs $need"
}

case "$STAGE" in
	all)    do_fetch; do_patch; do_configure; do_compile; do_stage; do_verify ;;
	fetch|patch|configure|compile|stage|verify) "do_$STAGE" ;;
	*) echo "unknown stage: $STAGE (try: list)" >&2; exit 2 ;;
esac
