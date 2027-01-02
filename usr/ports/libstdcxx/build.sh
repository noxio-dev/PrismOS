#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# Phase 4.3 -- C++ on PrismOS: libstdc++ cross-built with threads, the
# shared libgcc, and a hello.cpp-class proof (iostream, exceptions,
# std::thread) that runs as /usr/bin/cxxtest in the image.
#
# Why a second gcc build.  ports/toolchain/build.sh's gcc stage is the
# BOOTSTRAP compiler -- the one mlibc is built with, so it has to exist
# before any libc does: --without-headers --with-newlib --disable-shared,
# c + c++ front ends and a static libgcc, no C++ runtime.  libstdc++ asks
# for the opposite: a libc to compile against (mlibc, in the sysroot
# since phase 3.2, with libc.so since its last step), a thread model
# (posix: gthr-posix.h over mlibc's pthreads, phase 4.2's), and the shared
# libgcc -- exceptions only work across shared objects when ONE copy of the
# unwinder (libgcc_s.so.1) serves the executable and libstdc++.so.  This
# is the classic "gcc pass 2":
#
#   prep   a pristine gcc tree of its own (build/libstdcxx-src: extracted
#          from the tarball the toolchain stage fetched, so nothing that
#          stage patched earlier can be stale), the toolchain's triplet
#          patch applied, then prep.py teaching libstdc++'s generated
#          configure the triplet (host case, libtool's shared-library
#          support) -- every anchor asserted, see prep.py
#   gcc    configure --enable-threads=posix --enable-shared, NO
#          --without-headers / --with-newlib; make all-gcc all-target-libgcc
#          all-target-libstdc++-v3; install over the bootstrap compiler
#          (same names, same sysroot: mlibc is not rebuilt, and its
#          objects never saw libstdc++)
#   stage  build/cxx-out/{libstdc++.so.6, libgcc_s.so.1}, stripped, each
#          file named exactly after its SONAME (what a DT_NEEDED record
#          says and ld.so looks up in /usr/lib)
#   test   cxxtest.cpp compiled with the cross g++ and linked as the
#          dynamic PIE the loader expects -> build/cxx-out/cxxtest
#   verify the thread model, the ELF shape of the three binaries (verify.sh's
#          dyn mode for the executable and libstdc++.so), every DT_NEEDED
#          answered by something the image ships, and the symbol closure:
#          every strong undefined symbol of each object answered by the
#          objects it can see -- the promise the rtld would otherwise only
#          keep at run time.  A libc.so gap shows up HERE, named.
#
# Usage:
#   sh ports/libstdcxx/build.sh               # every stage, in order
#   sh ports/libstdcxx/build.sh stage <name>  # one stage
#   sh ports/libstdcxx/build.sh list
#
# Environment / flags:
#   --prefix <dir>    toolchain prefix (default build/toolchain/usr)
#   --jobs <n>        parallel jobs (default nproc, capped at 8)
#   GCC_VER           default 14.2.0 (must match the toolchain's)
#   CXX_FORCE=1       rebuild gcc even when the C++ runtime is installed
#
# Requirements: the real cross toolchain (ports/toolchain/build.sh: binutils +
# the bootstrap gcc + mlibc, with the dynamic half -- libc.so, ld.so).
set -e
# readelf / ld / gcc answers are parsed below: never in a translated wording
export LC_ALL=C

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
PREFIX=$REPO/build/toolchain/usr
SYSROOT=$PREFIX/x86_64-prismos
TSRC=$REPO/build/toolchain-src
SRC=$REPO/build/libstdcxx-src
OBJ=$REPO/build/gcc-cxx-obj
WORK=$REPO/build/cxx-work
OUT=$REPO/build/cxx-out
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8
GCC_VER=${GCC_VER:-14.2.0}
GMP_VER=${GMP_VER:-6.3.0}
MPFR_VER=${MPFR_VER:-4.2.1}
MPC_VER=${MPC_VER:-1.3.1}
STAGE=all

while [ $# -gt 0 ]; do
        case "$1" in
        --prefix) PREFIX=$2; SYSROOT=$2/x86_64-prismos; shift 2 ;;
        --jobs)   JOBS=$2; shift 2 ;;
        stage)    STAGE=$2; shift 2 ;;
        list)     echo "prep gcc stage test verify"; exit 0 ;;
        *) echo "usage: $0 [--prefix dir] [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
        esac
done

TOOLCHAIN_PORT=$REPO/usr/ports/toolchain
PORT=$REPO/usr/ports/libstdcxx
PATCH=$TOOLCHAIN_PORT/patches/gcc-$GCC_VER-prismos.patch
say() { printf '[libstdcxx/%s] %s\n' "$1" "$2"; }
fail() { echo "ports/libstdcxx: $*" >&2; exit 1; }

# The cross tools by name (build.sh of the toolchain installs them under
# the prefix; the bootstrap wrappers of bootstrap.sh answer to the same
# names but are not compilers).
CXX=$PREFIX/bin/x86_64-prismos-g++
LD=$PREFIX/bin/x86_64-prismos-ld
STRIP=$PREFIX/bin/x86_64-prismos-strip
RE=$PREFIX/bin/x86_64-prismos-readelf

need_toolchain() {
        [ -x "$PREFIX/bin/x86_64-prismos-gcc" ] && [ -x "$LD" ] \
                || fail "no cross toolchain in $PREFIX -- run \`sh ports/toolchain/build.sh\` first"
        if head -2 "$PREFIX/bin/x86_64-prismos-gcc" | grep -q 'bootstrap wrapper'; then
                fail "$PREFIX holds the bootstrap WRAPPERS, not a compiler -- run \`sh ports/toolchain/build.sh\` (binutils + gcc stages)"
        fi
        [ -f "$SYSROOT/usr/lib/libc.a" ] \
                || fail "no libc.a in the sysroot -- run \`make mlibc\` first"
}

# ---- stage: prep -------------------------------------------------------------
# The pass-2 source tree.  Rebuilt whenever the triplet patch, this script's
# prep or the tarball is newer than the tree: a tree that predates an edit
# of the patch must not survive it (patch -N on an old tree skips the
# hunks that changed and still exits 1 -- the silent half-patch).
do_prep() {
        need_toolchain
        mkdir -p "$SRC"
        if [ ! -f "$TSRC/gcc-$GCC_VER.tar.xz" ] || [ ! -d "$TSRC/gmp-$GMP_VER" ] \
                || [ ! -d "$TSRC/mpfr-$MPFR_VER" ] || [ ! -d "$TSRC/mpc-$MPC_VER" ]; then
                say prep "the toolchain's sources are not here yet -- stage fetch"
                sh "$TOOLCHAIN_PORT/build.sh" stage fetch
        fi
        MARK=$SRC/gcc-$GCC_VER/.prism-cxx-prepped
        if [ -f "$MARK" ] && [ -z "$(find "$PATCH" "$PORT/prep.py" "$TSRC/gcc-$GCC_VER.tar.xz" \
                        -newer "$MARK" -print -quit)" ]; then
                say prep "the tree is current -- keep it"
                return 0
        fi
        say prep "extracting gcc-$GCC_VER into $SRC"
        rm -rf "$SRC/gcc-$GCC_VER"
        tar -C "$SRC" -xf "$TSRC/gcc-$GCC_VER.tar.xz"
        ln -sfn "$TSRC/gmp-$GMP_VER" "$SRC/gcc-$GCC_VER/gmp"
        ln -sfn "$TSRC/mpfr-$MPFR_VER" "$SRC/gcc-$GCC_VER/mpfr"
        ln -sfn "$TSRC/mpc-$MPC_VER" "$SRC/gcc-$GCC_VER/mpc"
        say prep "the triplet patch (config.sub, config.gcc, libgcc, the target tm file)"
        patch -d "$SRC/gcc-$GCC_VER" -p1 --no-backup-if-mismatch < "$PATCH" \
                > "$SRC/gcc-patch.log" 2>&1 \
                || { tail -20 "$SRC/gcc-patch.log"; fail "the gcc patch did not apply to a pristine gcc-$GCC_VER"; }
        # the two anchors the C++ runtime stands on, checked in the patched
        # tree: a patch that applied but lost them would build a compiler
        # without threads or without a shared libgcc, and say nothing
        grep -q "thread_file='posix'" "$SRC/gcc-$GCC_VER/gcc/config.gcc" \
                || fail "gcc/config.gcc has no prismos thread_file='posix' after the patch"
        grep -q 'tmake_file="${tmake_file} t-slibgcc"' "$SRC/gcc-$GCC_VER/gcc/config.gcc" \
                || fail "gcc/config.gcc has no gcc-side t-slibgcc for prismos after the patch (the driver would not know the libgcc is shared)"
        grep -q "t-slibgcc" "$SRC/gcc-$GCC_VER/libgcc/config.host" \
                || fail "libgcc/config.host has no shared-libgcc line for prismos after the patch"
        say prep "libstdc++-v3: configure.host + configure (triplet, libtool shared libraries)"
        python3 -I "$PORT/prep.py" "$SRC/gcc-$GCC_VER"
        touch "$MARK"
}

# ---- stage: gcc --------------------------------------------------------------
do_gcc() {
        need_toolchain
        do_prep
        # libc.so: the sysroot's shared half.  libgcc_s.so.1 and
        # libstdc++.so.6 link against it, and configure's link probes
        # need a libc the linker can really use.
        if [ ! -f "$SYSROOT/usr/lib/libc.so" ]; then
                say gcc "no libc.so in the sysroot -- the toolchain's dynlib stage"
                sh "$TOOLCHAIN_PORT/build.sh" stage dynlib
        fi
        if [ -z "$CXX_FORCE" ] && [ -f "$OBJ/.installed" ] \
                && [ -z "$(find "$PATCH" "$PORT/prep.py" "$PORT/build.sh" \
                        -newer "$OBJ/.installed" -print -quit)" ] \
                && [ -n "$(find_lib libstdc++.so)" ]; then
                say gcc "the C++ runtime is installed and current (CXX_FORCE=1 to rebuild)"
                return 0
        fi
        export PATH="$PREFIX/bin:$PATH"
        # A configure made by an older version of this script is stale:
        # start the build directory over rather than patch it up.
        if [ -f "$OBJ/Makefile" ] && { [ "$PORT/build.sh" -nt "$OBJ/Makefile" ] \
                        || [ "$MARK" -nt "$OBJ/Makefile" ]; }; then
                say gcc "build.sh or the source tree changed since the last configure -- reconfiguring from scratch"
                rm -rf "$OBJ"
        fi
        mkdir -p "$OBJ"
        cd "$OBJ"
        if [ ! -f Makefile ]; then
                say gcc "configure --target=x86_64-prismos --enable-threads=posix --enable-shared"
                # What differs from the bootstrap compiler, and why:
                #  - no --without-headers / --with-newlib: libgcc and
                #    libstdc++ compile against mlibc's headers in the sysroot
                #    (inhibit_libc stays undefined, <stdlib.h> et al. are real)
                #  - --with-build-sysroot: --with-sysroot is the installed
                #    driver's sysroot; the not-yet-installed xgcc that builds
                #    libgcc and libstdc++ uses <build>/x86_64-prismos (empty)
                #    unless told -- "limits.h: No such file" in libgcc's
                #    configure, whose <limits.h> probe cannot see mlibc's
                #  - --enable-threads=posix: config.gcc's thread_file (the
                #    patch) -> gthr-posix.h, libstdc++'s _GLIBCXX_HAS_GTHREADS
                #  - --enable-shared: libgcc_s.so.1, libstdc++.so.6
                #  - --enable-clocale=generic: the generic locale model, the
                #    one a libc without glibc's __newlocale family can serve
                #  - --enable-libstdcxx-time=yes: steady_clock / system_clock
                #    on clock_gettime, sleep_for on nanosleep (the "auto" probe
                #    only knows the OS names it was taught)
                #  - --disable-multilib: one libgcc / libstdc++, in the
                #    sysroot's lib/
                #  - the rest off: runtimes nobody asked for (sanitizers,
                #    quadmath, gomp, itm, atomic, ssp, vtv), the backtrace
                #    library (std::stacktrace) and the PCH, whose only cost
                #    here is build time
                #  - LDFLAGS_FOR_TARGET: the link the kernel's loader maps --
                #    one protection per page (the rtld maps DSO segments with
                #    file mmap), no RELRO (the rtld ignores PT_GNU_RELRO of
                #    a DSO), a non-executable stack; the recipe of the
                #    toolchain's dl stage (libdlplug.so)
                #  - CXX="g++ -std=gnu++17": the HOST compiler of the build.  gcc
                #    14.2's libcody (the module mapper) does not compile as
                #    C++20 (char8_t: "S2C(const char8_t [2])"), and a recent host
                #    g++ defaults to C++20.  Host side only: the target's
                #    compiler is CXX_FOR_TARGET, libstdc++ keeps its own -std.
                #  - --with-as / --with-ld: the toolchain's binutils.  Without them
                #    the in-tree xgcc finds only the HOST's /usr/bin/ld (its -B
                #    dirs hold no ld), which links by accident on an x86-64 host
                #    and knows nothing of this target's emulation
                #  - -rpath-link <sysroot>/usr/lib: libc.so has DT_NEEDED ld.so
                #    (the rtld exports the __dlapi_* it wraps); a link against
                #    libc.so cannot resolve them without finding ld.so -- every
                #    configure link probe ("C compiler works", libtool's) fails
                #    otherwise and trips GCC_NO_EXECUTABLES.  What the toolchain's
                #    own dyn stage passes to ld for the same reason.
                #  - --as-needed: libstdc++ is linked with -lm, and a DT_NEEDED
                #    libm.so would be a file the image does not ship -- mlibc
                #    keeps the math functions in libc.so, so the library has
                #    nothing to give and as-needed drops the record (libc.so,
                #    libgcc_s.so.1: really used, kept)
                #  - -g0: the image strips anyway, and libstdc++ with debug
                #    info is a 30 MB link
                "$SRC/gcc-$GCC_VER/configure" \
                        --target=x86_64-prismos --prefix="$PREFIX" --with-sysroot="$SYSROOT" \
                        --with-build-sysroot="$SYSROOT" \
                        --with-as="$PREFIX/bin/x86_64-prismos-as" --with-ld="$PREFIX/bin/x86_64-prismos-ld" \
                        --enable-languages=c,c++ --enable-threads=posix --enable-shared \
                        --enable-__cxa_atexit --enable-clocale=generic \
                        --enable-libstdcxx-time=yes --disable-multilib \
                        --disable-bootstrap --disable-nls --disable-werror \
                        --disable-fixincludes --enable-checking=no \
                        --disable-libsanitizer --disable-libquadmath --disable-libgomp \
                        --disable-libitm --disable-libatomic --disable-libssp \
                        --disable-libvtv --disable-libstdcxx-backtrace \
                        --disable-libstdcxx-pch \
                        CXX="${CXX_HOST:-g++} -std=gnu++17" \
                        CFLAGS_FOR_TARGET="-O2 -g0" CXXFLAGS_FOR_TARGET="-O2 -g0" \
                        LDFLAGS_FOR_TARGET="-Wl,-z,max-page-size=4096 -Wl,-z,separate-code -Wl,-z,noexecstack -Wl,-z,norelro -Wl,-rpath-link,$SYSROOT/usr/lib -Wl,--as-needed" \
                        > "$OBJ/configure.log" 2>&1 \
                        || { tail -30 "$OBJ/configure.log"; fail "gcc configure failed (log: $OBJ/configure.log)"; }
        fi
        say gcc "make -j$JOBS all-gcc all-target-libgcc all-target-libstdc++-v3 (the long one)"
        make -j"$JOBS" all-gcc all-target-libgcc all-target-libstdc++-v3 \
                > "$OBJ/build.log" 2>&1 \
                || { show_first_error "$OBJ/build.log"; fail "gcc build failed (log: $OBJ/build.log)"; }
        say gcc "install over the bootstrap compiler"
        make install-gcc install-target-libgcc install-target-libstdc++-v3 \
                > "$OBJ/install.log" 2>&1 \
                || { tail -30 "$OBJ/install.log"; fail "gcc install failed (log: $OBJ/install.log)"; }
        touch "$OBJ/.installed"
        find_lib libstdc++.so >/dev/null \
                || fail "installed, but no libstdc++.so under $PREFIX: libtool built only the static library -- see $OBJ/configure.log and the libtool lines of libstdc++-v3/config.log (the shared-library support is prep.py's third anchor)"
        say gcc "$CXX + libgcc_s.so.1 + libstdc++.so.6 (threads: posix)"
}

# A parallel build buries its failure under other jobs' output: the LAST
# lines of the log are rarely the error.  Print the first real error with
# its context, then the failing make rule.
show_first_error() { # log
        echo "---- make rules that failed ----" >&2
        grep -E '\*\*\*.*Error [0-9]+' "$1" | head -8 >&2
        # a failed `configure-target-X` says nothing in build.log: the
        # reason is in that package's own config.log (the compile / link
        # probe that did not pass, with the compiler's message above it)
        for pkg in $(sed -n 's/.*\*\*\*.*configure-target-\([A-Za-z0-9+_-]*\)\].*/\1/p' "$1" | sort -u); do
                for d in "$OBJ/x86_64-prismos/$pkg" "$OBJ/x86_64-prismos/"*/"$pkg"; do
                        [ -f "$d/config.log" ] || continue
                        echo "---- $d/config.log: the failing probe ----" >&2
                        # configure writes its failure just BEFORE the "Cache
                        # variables" dump that ends config.log: the probe, with
                        # the compiler's own message, is the 60 lines above it
                        n=$(grep -n -m1 -E '^## Cache variables' "$d/config.log" | cut -d: -f1)
                        if [ -n "$n" ]; then
                                s=$((n > 60 ? n - 60 : 1))
                                sed -n "${s},${n}p" "$d/config.log" >&2
                                n=
                                break
                        fi
                        n=$(grep -n -E 'configure: error|cannot compute|C compiler cannot create|cannot run' "$d/config.log" | head -1 | cut -d: -f1)
                        if [ -n "$n" ]; then
                                s=$((n > 40 ? n - 40 : 1))
                                sed -n "${s},$((n + 3))p" "$d/config.log" >&2
                        else
                                tail -40 "$d/config.log" >&2
                        fi
                        break
                done
        done
}

# find_lib name: the installed file for a library name, wherever the
# multilib-less install put it (sysroot lib/ or the compiler's own dirs)
find_lib() {
        find "$PREFIX" \( -name "$1" -o -name "$1.[0-9]*" \) \( -type f -o -type l \) 2>/dev/null \
                | grep -v -e '-gdb' | sort | head -1
}

# the directory holding the installed C++ runtime libraries
libdir_of() {
        f=$(find_lib "$1")
        # on PrismOS $PREFIX is made of links, which find does not follow
        [ -n "$f" ] || f=$("$CXX" -print-file-name="$1")
        [ -f "$f" ] || fail "$1 is not installed under $PREFIX -- run the gcc stage"
        dirname "$f"
}

# ---- stage: stage ------------------------------------------------------------
# The two shared libraries as the image ships them: the real file of each
# (not the symlink chain), named after its SONAME, stripped of what ld.so
# never reads.
do_stage() {
        need_toolchain
        [ -n "$(find_lib libstdc++.so)" ] || do_gcc
        mkdir -p "$OUT"
        for lib in libstdc++.so libgcc_s.so; do
                f=$(find "$PREFIX" -name "$lib.[0-9]*" -type f 2>/dev/null | grep -v -e '-gdb' | sort | tail -1)
                [ -n "$f" ] || fail "no real $lib.N file under $PREFIX"
                soname=$($RE -dW "$f" | sed -n 's/.*SONAME.*\[\(.*\)\]/\1/p')
                [ -n "$soname" ] || fail "$f has no SONAME"
                rm -f "$OUT/$soname"
                cp "$f" "$OUT/$soname"
                "$STRIP" --strip-unneeded "$OUT/$soname"
                say stage "$soname  ($(wc -c < "$OUT/$soname") bytes, from $(basename "$f"))"
        done
        # libstdc++ is linked with -lm, so it carries DT_NEEDED libm.so.
        # mlibc keeps the math functions in libc.so and ships libm.so as an
        # empty stub (SONAME libm.so, no dependency): the record is harmless
        # but the loader must find the FILE, so the stub ships with the C++
        # runtime, as on any system whose libm is separate.
        [ -f "$SYSROOT/usr/lib/libm.so" ] || fail "no libm.so in the sysroot -- libstdc++ needs the stub (make mlibc)"
        rm -f "$OUT/libm.so"
        cp "$SYSROOT/usr/lib/libm.so" "$OUT/libm.so"
        say stage "libm.so  ($(wc -c < "$OUT/libm.so") bytes, mlibc's stub)"
}

# ---- stage: test -------------------------------------------------------------
# The program, linked the way the toolchain's dyn stage links hello (the
# driver does not assemble the loader's contract by itself): PT_INTERP
# /lib/ld.so, -z now (the rtld cannot lazy-bind), one protection per page,
# the dynamic crt sandwich -- plus the C++ runtime.  The libgcc order is the
# driver's own for a shared libgcc: -lgcc_s first, so every _Unwind_* of
# the program resolves to the ONE unwinder in libgcc_s.so.1 (a static copy
# from libgcc.a would split the frame registry in two); libgcc.a only
# supplies what the DSO does not export.
do_test() {
        need_toolchain
        # on PrismOS the runtime is the system's own
        [ -f "$OUT/libstdc++.so.6" ] || [ "$(uname -s)" = PrismOS ] || do_stage
        mkdir -p "$WORK" "$OUT"
        say test "compiling cxxtest.cpp (g++, -fPIE, unwind tables on)"
        "$CXX" -std=gnu++17 -O2 -Wall -Wextra -fPIE -c \
                "$PORT/cxxtest/cxxtest.cpp" -o "$WORK/cxxtest.o"
        CC=$PREFIX/bin/x86_64-prismos-gcc
        CRTBEGIN=$($CC -print-file-name=crtbeginS.o)
        CRTEND=$($CC -print-file-name=crtendS.o)
        STDDIR=$(libdir_of libstdc++.so)
        GCCDIR=$(libdir_of libgcc_s.so)
        LIBGCC=$($CC -print-libgcc-file-name)
        # -lm only when the sysroot has one, and then only if something in
        # the link uses it: a stub libm.so must not become a DT_NEEDED the
        # image has no file for
        LIBM=
        for d in "$SYSROOT/usr/lib" "$SYSROOT/lib"; do
                { [ -e "$d/libm.so" ] || [ -e "$d/libm.a" ]; } && LIBM=-lm
        done
        say test "linking the dynamic PIE (libstdc++.so.6, libgcc_s.so.1, libc.so)"
        # shellcheck disable=SC2086
        "$LD" -m elf_x86_64 -pie \
                --dynamic-linker /lib/ld.so -z now -z separate-code \
                -z max-page-size=4096 -z noexecstack -z norelro -e _start \
                -o "$OUT/cxxtest" \
                "$SYSROOT/usr/lib/Scrt1.o" "$SYSROOT/usr/lib/crti.o" \
                "$CRTBEGIN" "$WORK/cxxtest.o" \
                -L"$STDDIR" -L"$GCCDIR" -L"$SYSROOT/usr/lib" -L"$SYSROOT/lib" \
                -rpath-link "$STDDIR" -rpath-link "$GCCDIR" -rpath-link "$SYSROOT/usr/lib" \
                -lstdc++ --push-state --as-needed $LIBM --pop-state \
                -lgcc_s "$LIBGCC" -lc -lgcc_s "$LIBGCC" \
                "$CRTEND" "$SYSROOT/usr/lib/crtn.o"
        "$STRIP" --strip-unneeded "$OUT/cxxtest"
        say test "$OUT/cxxtest"
}

# ---- stage: verify -----------------------------------------------------------
do_verify() {
        need_toolchain
        [ -f "$OUT/cxxtest" ] || do_test
        bad=0
        ok()  { say verify "ok   $1"; }
        bad() { say verify "FAIL $1"; bad=1; }

        # the thread model the compiler was built with
        tm=$("$CXX" -v 2>&1 | sed -n 's/^Thread model: //p')
        if [ "$tm" = posix ]; then ok "g++ thread model: posix"; else bad "g++ thread model is '${tm:-unknown}', not posix"; fi

        # the driver must know the libgcc is shared: a -shared link names
        # -lgcc_s, and libstdc++.so.6 records DT_NEEDED libgcc_s.so.1 (one
        # unwinder, not a static libgcc_eh copy per binary)
        if "$CXX" -### -shared -x c++ /dev/null -o /dev/null 2>&1 | grep -q -e '"-lgcc_s"\|-lgcc_s'; then
                ok "g++ -shared links -lgcc_s (ENABLE_SHARED_LIBGCC)"
        else
                bad "g++ -shared does not link -lgcc_s: the driver was built without the shared libgcc (gcc-side t-slibgcc)"
        fi
        if LC_ALL=C "$RE" -dW "$OUT/libstdc++.so.6" | grep -q 'NEEDED.*libgcc_s.so.1'; then
                ok "libstdc++.so.6 records DT_NEEDED libgcc_s.so.1"
        else
                bad "libstdc++.so.6 has no DT_NEEDED libgcc_s.so.1"
        fi

        # what libstdc++.so must export when it was really built with
        # threads, a shared unwinder, and the C++ ABI the test needs
        # (a versioned export reads name@@VERSION in readelf: compare the bare name)
        has_sym() { "$RE" --dyn-syms -W "$1" | awk -v s="$2" '{ n = $8; sub(/@.*/, "", n) } $7 != "UND" && n == s { f = 1 } END { exit !f }'; }
        for s in _ZNSt6thread4joinEv __cxa_throw __cxa_allocate_exception \
                 __gxx_personality_v0 __cxa_guard_acquire __cxa_get_globals _ZSt4cout; do
                if has_sym "$OUT/libstdc++.so.6" "$s"; then
                        ok "libstdc++.so.6 exports $s"
                elif [ "$s" = _ZNSt6thread4joinEv ]; then
                        bad "libstdc++.so.6 lacks std::thread::join: it was built WITHOUT _GLIBCXX_HAS_GTHREADS (see $OBJ/configure.log, libstdc++-v3/config.log)"
                else
                        bad "libstdc++.so.6 does not export $s"
                fi
        done
        for s in _Unwind_RaiseException _Unwind_Resume _Unwind_GetIP _Unwind_Find_FDE \
                 __register_frame_info __deregister_frame_info; do
                if has_sym "$OUT/libgcc_s.so.1" "$s"; then
                        ok "libgcc_s.so.1 exports $s"
                else
                        bad "libgcc_s.so.1 does not export $s"
                fi
        done

        # the loader contract of the executable + libstdc++.so, then the
        # shape of libgcc_s.so.1 the same way
        say verify "verify.sh dyn: cxxtest (PT_INTERP, three DT_NEEDED, BIND_NOW, the PLT) + libstdc++.so.6"
        if env PRISM_VERIFY_NEEDED="libstdc++.so.6 libgcc_s.so.1 libc.so" \
                PRISM_VERIFY_RAW=0 \
                PRISM_VERIFY_DSO="$OUT/libstdc++.so.6" \
                PRISM_VERIFY_DSO_SONAME="libstdc++.so.6" \
                PRISM_VERIFY_DSO_SYMBOLS="__cxa_throw __gxx_personality_v0 _ZNSt6thread4joinEv" \
                sh "$TOOLCHAIN_PORT/verify.sh" "$OUT/cxxtest" "$SYSROOT" dyn; then
                ok "verify.sh dyn"
        else
                bad "verify.sh dyn"
        fi

        for f in "$OUT/libstdc++.so.6" "$OUT/libgcc_s.so.1"; do
                n=$(basename "$f")
                hdrs=$($RE -lW "$f")
                dyns=$($RE -dW "$f")
                if echo "$hdrs" | grep -q INTERP; then bad "$n has a PT_INTERP"; else ok "$n: no PT_INTERP"; fi
                if echo "$dyns" | grep -q TEXTREL; then bad "$n has text relocations"; else ok "$n: no text relocations"; fi
                # every PT_LOAD page-aligned at 4096 at most (the rtld maps each with file mmap)
                big=$(echo "$hdrs" | awk '$1 == "LOAD" && $NF != "0x1000" {print $NF}' | sort -u | tr '\n' ' ')
                if [ -z "$big" ]; then ok "$n: PT_LOAD alignment 0x1000"; else bad "$n: PT_LOAD alignment is $big (not 0x1000: max-page-size did not reach the link)"; fi
        done

        # every DT_NEEDED must be a file the image ships
        shipped="libc.so libm.so libstdc++.so.6 libgcc_s.so.1"
        for f in "$OUT/cxxtest" "$OUT/libstdc++.so.6" "$OUT/libgcc_s.so.1"; do
                for need in $($RE -dW "$f" | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p'); do
                        case " $shipped " in
                        *" $need "*) ;;
                        *) bad "$(basename "$f") needs $need, which the image does not ship (add the file, or link without it)" ;;
                        esac
                done
        done
        ok "DT_NEEDED sets checked against what the image ships ($shipped)"

        # symbol closure
        und_of() { "$RE" --dyn-syms -W "$1" | awk '$7 == "UND" && $5 != "WEAK" && $8 != "" {print $8}' | sed 's/@.*//' | sort -u; }
        def_of() { "$RE" --dyn-syms -W "$1" | awk '$7 != "UND" && $8 != "" {print $8}' | sed 's/@.*//' | sort -u; }
        mkdir -p "$WORK"
        LIBC=$SYSROOT/usr/lib/libc.so
        def_of "$LIBC" > "$WORK/def-libc.txt"
        def_of "$OUT/libgcc_s.so.1" > "$WORK/def-gcc.txt"
        def_of "$OUT/libstdc++.so.6" > "$WORK/def-std.txt"
        def_of "$OUT/cxxtest" > "$WORK/def-exe.txt"
        closure() { # object defs...
                obj=$1; shift
                cat "$@" | sort -u > "$WORK/visible.txt"
                miss=
                for s in $(und_of "$obj"); do
                        grep -qx -- "$s" "$WORK/visible.txt" || miss="$miss $s"
                done
                if [ -n "$miss" ]; then
                        bad "$(basename "$obj"): strong undefined symbols nothing provides:$miss"
                else
                        ok "$(basename "$obj"): every strong UND answered"
                fi
        }
        closure "$OUT/libgcc_s.so.1" "$WORK/def-gcc.txt" "$WORK/def-libc.txt"
        closure "$OUT/libstdc++.so.6" "$WORK/def-std.txt" "$WORK/def-gcc.txt" "$WORK/def-libc.txt"
        closure "$OUT/cxxtest" "$WORK/def-exe.txt" "$WORK/def-std.txt" "$WORK/def-gcc.txt" "$WORK/def-libc.txt"

        # the pthread hook libgcc / libstdc++ test for at run time: with it
        # absent (a weak reference resolving to 0) the runtime believes the
        # program is single-threaded and its locks become no-ops
        if has_sym "$LIBC" pthread_cancel; then
                ok "libc.so exports pthread_cancel (libgcc's __gthread_active_p probe)"
        else
                bad "libc.so does not export pthread_cancel: __gthread_active_p() would say 'no threads' and every libstdc++ lock would be a no-op"
        fi

        [ "$bad" -eq 0 ] || fail "the C++ runtime failed verification (see FAIL lines above)"
        say verify "the C++ runtime is well formed: run /usr/bin/cxxtest in the image for the proof"
}

case "$STAGE" in
        all)    do_prep; do_gcc; do_stage; do_test; do_verify ;;
        prep)   do_prep ;;
        gcc)    do_gcc ;;
        stage)  do_stage ;;
        test)   do_test ;;
        verify) do_verify ;;
        *) echo "unknown stage: $STAGE (try: list)" >&2; exit 2 ;;
esac