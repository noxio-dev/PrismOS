#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# Phase 3.2, steps 3 + 4 -- the real cross toolchain: binutils + GCC for
# x86_64-prismos, then mlibc rebuilt with it, then the four /bin programs
# ported to it.  The phase's todo, verbatim: "build mlibc with Meson against
# a cross C/C++ compiler (headers first, then the compiler, then the
# library), install it into a sysroot" (step 3) and "port /bin/hello,
# /bin/fork, /bin/fd and /bin/posix from the mini libc (usr/lib) to mlibc"
# (step 4).
#
# The order this script drives:
#
#   1. headers   (bootstrap.sh stage headers) -- mlibc's headers land in the
#                 sysroot first, because that is what a cross compiler is
#                 built against (--with-sysroot).
#   2. compiler  binutils (as / ld / ar for the target) and GCC (c + c++,
#                 --without-headers: the compilers and libgcc -- no target
#                 runtime, because mlibc *is* the target runtime) -- both
#                 taught the x86_64-prismos triplet by the two patches in
#                 patches/ (config.sub's OS list + the generic ELF target
#                 cases; the same three-line surgery every new OS does to
#                 gcc and binutils, SerenityOS's x86_64-pc-serenity being
#                 the family recipe).
#   3. library   mlibc proper, rebuilt with the real cross compiler under the
#                 same meson cross file -- the bootstrap wrappers of
#                 bootstrap.sh are simply answered by real binaries now.
#   4. (pkgs)    the /bin programs are pkg/ packages now -- tools/prism.py
#                builds them from the Makefile (`make pkgs`) on the finished
#                toolchain; `stage hello` (the step-3 proof) remains
#                runnable on its own.
#   5. dynlib     the dynamic half of the library, phase 3.2's last step:
#                 mlibc rebuilt with -Ddefault_library=both under the same
#                 cross file -- the sysroot gains libc.so (the C library as
#                 an ET_DYN with its own PT_LOAD / PT_TLS / PT_GNU_RELRO)
#                 and ld.so (the rtld, an ET_DYN linked -nostdlib that
#                 relocates itself from its own _DYNAMIC and then the
#                 program it is the PT_INTERP of).
#   6. dyn        the proof executable: pkg/hello/src/hello.c again, but
#                 linked dynamically -- PT_INTERP /lib/ld.so, DT_NEEDED
#                 libc.so, -z now (mlibc's rtld fills GOT[1]/GOT[2] with
#                 NULL: lazy binding is not an option, BIND_NOW is),
#                 everything else the same sandwich of crt objects.
#
# Usage:
#   sh usr/ports/toolchain/build.sh                # every stage, in order
#   sh usr/ports/toolchain/build.sh stage <name>   # one stage
#   sh usr/ports/toolchain/build.sh list
#
# Environment / flags:
#   --prefix <dir>    toolchain prefix (default build/toolchain/usr)
#   --src <dir>       sources directory (default build/toolchain-src)
#   --jobs <n>        parallel jobs (default nproc, capped at 8)
#   BINUTILS_VER      default 2.44
#   GCC_VER           default 14.2.0
#   MIRROR            default https://mirrors.kernel.org/gnu
#
# Requirements: a C/C++ compiler and make for the host (it builds the cross
# tools), meson + ninja (for the mlibc stages), and the network for the
# tarballs (stage fetch).  Everything lands under build/toolchain/usr:
# the bin/x86_64-prismos-* tools and the x86_64-prismos/ sysroot.
set -e

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
PREFIX=$REPO/build/toolchain/usr
SRC=$REPO/build/toolchain-src
SYSROOT=$PREFIX/x86_64-prismos
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8
BINUTILS_VER=${BINUTILS_VER:-2.44}
GCC_VER=${GCC_VER:-14.2.0}
MIRROR=${MIRROR:-https://mirrors.kernel.org/gnu}
GMP_VER=${GMP_VER:-6.3.0}
MPFR_VER=${MPFR_VER:-4.2.1}
MPC_VER=${MPC_VER:-1.3.1}
STAGE=all

# The Linux UAPI set the port carries (phase 3.4), installed beside
# mlibc's own headers -- see usr/ports/mlibc/linux-headers/PROVENANCE.txt.
install_uapi() {
        mkdir -p "$SYSROOT/usr/include"
        cp -r "$REPO/usr/ports/mlibc/linux-headers/linux" "$SYSROOT/usr/include/"
        cp -r "$REPO/usr/ports/mlibc/linux-headers/asm" "$SYSROOT/usr/include/"
        cp -r "$REPO/usr/ports/mlibc/linux-headers/asm-generic" "$SYSROOT/usr/include/"
        cp -r "$REPO/usr/ports/mlibc/linux-headers/drm" "$SYSROOT/usr/include/"
}

while [ $# -gt 0 ]; do
        case "$1" in
        --prefix) PREFIX=$2; SYSROOT=$2/x86_64-prismos; shift 2 ;;
        --sysroot) SYSROOT=$2; shift 2 ;;
        --src)    SRC=$2; shift 2 ;;
        --jobs)   JOBS=$2; shift 2 ;;
        stage)    STAGE=$2; shift 2 ;;
        list)     echo "fetch binutils gcc mlibc hello verify dynlib dyn dl dynverify"; exit 0 ;;
        *) echo "usage: $0 [--prefix dir] [--sysroot dir] [--src dir] [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
        esac
done

PATCHES=$REPO/usr/ports/toolchain/patches
say() { printf '[build/%s] %s\n' "$1" "$2"; }

# fetch_tar file url [url ...] -- the first URL that yields a readable
# tarball wins.  --fail fails on HTTP errors instead of saving an error
# page under the tarball's name (which once poisoned the sources cache),
# -L follows the mirror's redirects, and `tar tf` (compression detected
# by tar itself) rejects anything that is not an archive, the resume
# included; a failed attempt drops the .part so it cannot poison the
# next run, the next attempt starts over without the resume, and a
# mirror that keeps erroring hands over to the next URL.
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
        echo "usr/ports/toolchain: $f: the download failed or is not a tarball" >&2
        exit 1
}

# ---- stage: fetch ------------------------------------------------------------
# The tarballs, the prerequisites (gmp / mpfr / mpc, linked into gcc's tree
# so its build builds them), and the two triplet patches.
# FETCH_NO_BINUTILS=1: only gcc and its libraries (usr/ports/gcc-native).
do_fetch() {
        mkdir -p "$SRC"
        cd "$SRC"
        # What no port builds: five of the six files of gcc, minutes on PrismOS.
        # Not gcc/ada, whose options are in the C compiler's table, nor what the
        # build reads of the tests: gcc's selftests, libstdc++'s Makefile.in.
        skip=
        [ "$(uname -s)" != PrismOS ] || for d in 'gcc/testsuite/[!s]*' 'libstdc++-v3/testsuite/[!M]*' libgo libphobos; do
                skip="$skip --exclude=gcc-$GCC_VER/$d"
        done
        for a in binutils/binutils-$BINUTILS_VER.tar.xz \
                 gcc/gcc-$GCC_VER/gcc-$GCC_VER.tar.xz \
                 gmp/gmp-$GMP_VER.tar.xz \
                 mpfr/mpfr-$MPFR_VER.tar.xz \
                 mpc/mpc-$MPC_VER.tar.gz; do
                case $a in binutils/*) [ -z "$FETCH_NO_BINUTILS" ] || continue ;; esac
                f=$(basename "$a")
                d=${f%.tar.*}
                if [ ! -f "$f" ]; then
                        say fetch "$f"
                        fetch_tar "$f" "$MIRROR/$a" "https://ftp.gnu.org/gnu/$a"
                elif [ ! -d "$d" ] && [ "$(wc -c < "$f")" -lt 200000 ]; then
                        say fetch "$f: not a readable tarball (a failed download saved an error page), refetching"
                        rm -f "$f"
                        say fetch "$f"
                        fetch_tar "$f" "$MIRROR/$a" "https://ftp.gnu.org/gnu/$a"
                fi
        done
        for a in binutils-$BINUTILS_VER.tar.xz gcc-$GCC_VER.tar.xz \
                 gmp-$GMP_VER.tar.xz mpfr-$MPFR_VER.tar.xz mpc-$MPC_VER.tar.gz; do
                case $a in binutils-*) [ -z "$FETCH_NO_BINUTILS" ] || continue ;; esac
                d=${a%.tar.*}
                if [ ! -d "$d" ]; then
                        say fetch "extracting $a"
                        case $a in
                        gcc-*)    tar x $skip -f "$a" ;;
                        *.tar.xz) tar xf "$a" ;;
                        *.tar.gz) tar xzf "$a" ;;
                        esac
                fi
        done
        # gcc builds the three prerequisites in-tree when they are symlinks here
        ln -sfn "$SRC/gmp-$GMP_VER" "$SRC/gcc-$GCC_VER/gmp"
        ln -sfn "$SRC/mpfr-$MPFR_VER" "$SRC/gcc-$GCC_VER/mpfr"
        ln -sfn "$SRC/mpc-$MPC_VER" "$SRC/gcc-$GCC_VER/mpc"
        # Teach both trees the triplet: config.sub's OS list, bfd's / ld's / gas's
        # ELF cases, gcc's config.gcc and libgcc's config.host.
        [ -n "$FETCH_NO_BINUTILS" ] || patch -d "$SRC/binutils-$BINUTILS_VER" -p1 -N --no-backup-if-mismatch \
                < "$PATCHES/binutils-$BINUTILS_VER-prismos.patch" \
                || [ $? -eq 1 ]   # already applied
        patch -d "$SRC/gcc-$GCC_VER" -p1 -N --no-backup-if-mismatch \
                < "$PATCHES/gcc-$GCC_VER-prismos.patch" \
                || [ $? -eq 1 ]
        say fetch "sources ready in $SRC (patched for x86_64-prismos)"
}

# ---- stage: binutils ---------------------------------------------------------
do_binutils() {
        [ -d "$SRC/binutils-$BINUTILS_VER" ] || do_fetch
        rm -rf "$REPO/build/binutils-obj"
        mkdir -p "$REPO/build/binutils-obj"
        cd "$REPO/build/binutils-obj"
        [ -x "$PREFIX/bin/x86_64-prismos-ld" ] && { say binutils "already installed"; return 0; }
        say binutils "configure --target=x86_64-prismos"
        "$SRC/binutils-$BINUTILS_VER/configure" \
                --target=x86_64-prismos --prefix="$PREFIX" --with-sysroot="$SYSROOT" \
                --disable-nls --disable-werror --enable-deterministic-archives \
                --disable-gdb --disable-gprof --disable-libctf \
                > "$SRC/binutils-configure.log" 2>&1 || { tail -20 "$SRC/binutils-configure.log"; exit 1; }
        say binutils "make -j$JOBS (as, ld, ar, ranlib, strip, objcopy...)"
        make -j"$JOBS" > "$SRC/binutils-build.log" 2>&1 || { tail -20 "$SRC/binutils-build.log"; exit 1; }
        make install > "$SRC/binutils-install.log" 2>&1
        say binutils "$PREFIX/bin/x86_64-prismos-{as,ld,ar,...}"
}

# ---- stage: gcc --------------------------------------------------------------
# The bootstrap compiler: c + c++, --without-headers (no target runtime --
# libgcc only, which needs nothing from a libc), built against the sysroot
# the headers stage filled.  This is the "then the compiler" of the phase's
# todo; it replaces bootstrap.sh's wrappers under the same names.
do_gcc() {
        [ -d "$SRC/gcc-$GCC_VER" ] || do_fetch
        [ -x "$PREFIX/bin/x86_64-prismos-gcc" ] && ! head -2 "$PREFIX/bin/x86_64-prismos-gcc" | grep -q 'bootstrap wrapper' \
                && { say gcc "already installed"; return 0; }
        # headers first: libgcc's unwinder includes <pthread.h>
        if [ ! -f "$SYSROOT/usr/include/pthread.h" ]; then
                for stage in wrappers headers; do
                        sh "$REPO/usr/ports/toolchain/bootstrap.sh" --prefix "$PREFIX" stage $stage
                done
        fi
        mkdir -p "$REPO/build/gcc-obj"
        cd "$REPO/build/gcc-obj"
        if [ ! -f Makefile ]; then
                say gcc "configure --target=x86_64-prismos --without-headers"
                # --with-newlib + --without-headers is what sets inhibit_libc: the
                # cross compiler being built before mlibc proper exists, libgcc must
                # not include any libc header (tsystem.h guards them all behind
                # #ifdef inhibit_libc).  --disable-fixincludes keeps fixincludes from
                # copying a partial shadow of the sysroot's mlibc headers into
                # gcc/include-fixed -- headers whose <abi-bits/...> includes would
                # then dangle; mlibc's headers need no fixing anyway.  --with-sysroot
                # stays: the installed driver finds the sysroot this build filled.
                # The -std: GCC 16 defaults to C++20, whose u8"" libcody cannot take.
                CC="${CC:-gcc -std=gnu17}" CXX="${CXX:-g++ -std=gnu++17}" \
                "$SRC/gcc-$GCC_VER/configure" \
                        --target=x86_64-prismos --prefix="$PREFIX" --with-sysroot="$SYSROOT" \
                        --without-headers --with-newlib --disable-fixincludes \
                        --enable-languages=c,c++ \
                        --disable-bootstrap --disable-nls --disable-werror \
                        --disable-shared --enable-checking=no \
                        > "$SRC/gcc-configure.log" 2>&1 || { tail -20 "$SRC/gcc-configure.log"; exit 1; }
        fi
        say gcc "make -j$JOBS all-gcc all-target-libgcc (the long one)"
        # --sysroot: gcc looks for its own relative to where it runs, and here that
        # is gcc-obj/x86_64-prismos, where libgcc is built, without a header.
        set -- CFLAGS_FOR_TARGET="-g -O2 --sysroot=$SYSROOT"
        make -j"$JOBS" "$@" all-gcc all-target-libgcc > "$SRC/gcc-build.log" 2>&1 \
                || { grep -E 'error:|\*\*\*' "$SRC/gcc-build.log" | head -20; exit 1; }
        make "$@" install-gcc install-target-libgcc > "$SRC/gcc-install.log" 2>&1 \
                || { tail -20 "$SRC/gcc-install.log"; exit 1; }
        say gcc "$PREFIX/bin/x86_64-prismos-{gcc,g++} + libgcc + the crt stuff"
}

# ---- stage: mlibc ------------------------------------------------------------
# "Then the library": mlibc rebuilt with the real cross compiler.  Same cross
# file as bootstrap.sh used -- the names it asks for are now real tools.
do_mlibc() {
        MLIBC=$REPO/build/mlibc
        [ -d "$MLIBC" ] || sh "$REPO/usr/ports/toolchain/bootstrap.sh" stage mlibc
        export PATH="$PREFIX/bin:$PATH"
        rm -rf "$REPO/build/mlibc-cross"
        say mlibc "meson setup against the cross gcc"
        meson setup "$REPO/build/mlibc-cross" "$MLIBC" \
                --cross-file "$REPO/usr/ports/toolchain/cross.txt" \
                --prefix=/usr \
                -Ddefault_library=static -Dbuild_tests=false \
                -Dlinux_kernel_headers="$REPO/usr/ports/mlibc/linux-headers" \
                >/dev/null
        ninja -C "$REPO/build/mlibc-cross" -j "$JOBS"
        meson install -C "$REPO/build/mlibc-cross" --destdir "$SYSROOT" >/dev/null
        install_uapi
        say mlibc "libc.a + crt objects (cross-built) in $SYSROOT/usr/lib"
}

# ---- stages: hello + verify (bootstrap.sh's, now on the real tools) ----------
do_hello()  { sh "$REPO/usr/ports/toolchain/bootstrap.sh" stage hello; }
do_verify() { sh "$REPO/usr/ports/toolchain/bootstrap.sh" stage verify; }

# ---- stage: dynlib -----------------------------------------------------------
# The dynamic half of the library (phase 3.2's last step).  A second meson
# build of the same patched tree: -Ddefault_library=both builds the static
# libc.a AND the shared libc.so + ld.so, from the same sources with the same
# cross file -- the four /bin programs' static links never notice.  ld.so is
# mlibc's rtld (options/rtld): linked -nostdlib, an ET_DYN whose _start runs
# relocateSelf on its own _DYNAMIC before anything else; the kernel maps it
# unrelocated at USER_INTERP_BASE and hands it AT_BASE / AT_PHDR / AT_PHNUM /
# AT_ENTRY (sys/kern/src/user/elf.rs).  The flags in the patch that matter
# here: MLIBC_MAP_DSO_SEGMENTS (ld.so maps library segments with file mmap
# through sys_vm_map -- exactly what the kernel's MAP_PRIVATE file mmap is
# for) and MLIBC_MMAP_ALLOCATE_DSO (each DSO's span is reserved with an
# anonymous PROT_NONE mmap first -- the kernel's supervisor-only pages).
do_dynlib() {
        MLIBC=$REPO/build/mlibc
        [ -d "$MLIBC" ] || sh "$REPO/usr/ports/toolchain/bootstrap.sh" stage mlibc
        export PATH="$PREFIX/bin:$PATH"
        rm -rf "$REPO/build/mlibc-shared"
        # stdio.cpp makes 22 MB of assembly: more than PrismOS's /tmp holds
        mkdir -p "$REPO/build/tmp"
        export TMPDIR="$REPO/build/tmp"
        say dynlib "meson setup against the cross gcc (default_library=both)"
        meson setup "$REPO/build/mlibc-shared" "$MLIBC" \
                --cross-file "$REPO/usr/ports/toolchain/cross.txt" \
                --prefix=/usr \
                -Ddefault_library=both -Dbuild_tests=false \
                -Dlinux_kernel_headers="$REPO/usr/ports/mlibc/linux-headers" \
                >/dev/null
        ninja -C "$REPO/build/mlibc-shared" -j "$JOBS"
        meson install -C "$REPO/build/mlibc-shared" --destdir "$SYSROOT" >/dev/null
        install_uapi
        say dynlib "libc.so + ld.so (cross-built) in $SYSROOT/usr/lib"
}

# ---- stage: dyn ---------------------------------------------------------------
# The proof executable of phase 3.2's last step: hello, dynamically linked.
# The same source and the same compile flags as the app (pkg/hello) -- only
# the link changes: no --no-dynamic-linker, --dynamic-linker /lib/ld.so (the
# path the kernel's PT_INTERP handling reads from the VFS at execve), -lc
# resolved against the sysroot's libc.so (ld records DT_NEEDED libc.so, the
# basename ld.so will look for in /lib and /usr/lib at run time), and -z now
# -- BIND_NOW, because mlibc's rtld zeroes GOT[1]/GOT[2] and cannot lazy-bind.
# The crt sandwich is the dynamic one: Scrt1 (the PIE _start) + crti/crtn +
# crtbeginS/crtendS (gcc's -shared halves).
do_dyn() {
        # The dynamic half must be as fresh as the port: the sysroot's
        # libc.so is what the image ships (usr/lib/libc.so) and every
        # dynamic program answers through it -- a stale one turns any
        # sysdep added after its build into mlibc's missing-sysdep
        # ENOSYS at run time (a nano whose ncurses could not load the
        # terminfo, its access() riding an Access-less libc -- found the
        # hard way, phase 4.2).  Current when nothing under usr/ports/mlibc
        # is newer than the libc.so this stage produced; the static half
        # is the stamp's business (bootstrap.sh).
        if [ -f "$SYSROOT/usr/lib/libc.so" ] \
                        && [ -z "$(find "$REPO/usr/ports/mlibc" -newer "$SYSROOT/usr/lib/libc.so" -print -quit)" ]; then
                say dyn "dynamic libc current with the port -- keep it"
        else
                do_dynlib
        fi
        CC=$PREFIX/bin/x86_64-prismos-gcc
        LD=$PREFIX/bin/x86_64-prismos-ld
        GCCINC=$($CC -print-file-name=include)
        OUTDIR=$REPO/build/usr/bin-mlibc-dyn
        mkdir -p "$OUTDIR"

        say dyn "compiling pkg/hello/src/hello.c (same flags as the static port)"
        $CC -c "$REPO/usr/pkg/hello/src/hello.c" -o "$OUTDIR/hello.o" \
                -O2 -Wall -Wextra -ffreestanding -fPIE \
                -fno-stack-protector -fno-asynchronous-unwind-tables -fno-math-errno \
                -nostdinc -isystem "$GCCINC" -isystem "$SYSROOT/usr/include" -I "$REPO/usr/pkg/include"

        say dyn "linking the dynamic PIE (PT_INTERP /lib/ld.so, DT_NEEDED libc.so, -z now)"
        CRTBEGIN=$($CC -print-file-name=crtbeginS.o)
        CRTEND=$($CC -print-file-name=crtendS.o)
        if ! $LD -m elf_x86_64 -pie \
              --dynamic-linker /lib/ld.so -z now -z separate-code \
              -z max-page-size=4096 -z noexecstack -z norelro -e _start \
              -o "$OUTDIR/hello" \
              "$SYSROOT/usr/lib/Scrt1.o" "$SYSROOT/usr/lib/crti.o" \
              "$CRTBEGIN" "$OUTDIR/hello.o" \
              -L"$SYSROOT/usr/lib" -rpath-link "$SYSROOT/usr/lib" -lc \
              "$CRTEND" "$SYSROOT/usr/lib/crtn.o" 2>/dev/null; then
                say dyn "retrying with libgcc (compiler intrinsics)"
                LIBGCC=$($CC -print-libgcc-file-name)
                $LD -m elf_x86_64 -pie \
                      --dynamic-linker /lib/ld.so -z now -z separate-code \
                      -z max-page-size=4096 -z noexecstack -z norelro -e _start \
                      -o "$OUTDIR/hello" \
                      "$SYSROOT/usr/lib/Scrt1.o" "$SYSROOT/usr/lib/crti.o" \
                      "$CRTBEGIN" "$OUTDIR/hello.o" \
                      -L"$SYSROOT/usr/lib" -rpath-link "$SYSROOT/usr/lib" -lc "$LIBGCC" \
                      "$CRTEND" "$SYSROOT/usr/lib/crtn.o"
        fi
        say dyn "build/usr/bin-mlibc-dyn/hello"
}

# ---- stage: dl ----------------------------------------------------------------
# dlopen / dlsym from ring 3 (docs/XORG.md, 3.2 -- Xorg loads its drivers and
# extensions as shared objects).  The machinery is mlibc's: dlfcn.cpp in
# libc.so wraps the rtld's __dlapi_* exports (ld.so), and the rtld binds
# eagerly, so a plain DSO needs nothing special.  This stage builds the
# proof, shaped like an Xorg module and the server that loads it:
#
#   libdlplug.so   the plug-in: a DSO with no crt and no entry (the recipe
#                  of usr/ports/nano's -shared answer -- -z norelro because the
#                  rtld ignores PT_GNU_RELRO of a DSO, one protection per
#                  page because ld.so maps segments with file mmap), linked
#                  against libc.so, importing a symbol from the host
#   dltest         the host: the dynamic PIE of do_dyn plus --export-dynamic
#                  (the way Xorg's executable exports the API its modules
#                  call), carrying PT_INTERP /lib/ld.so and DT_NEEDED
#                  libc.so; it dlopen()s /usr/lib/libdlplug.so
#
# Both land in build/usr/bin-mlibc-dyn/ (the image takes them from there:
# /usr/bin/dltest, /usr/lib/libdlplug.so); the stage checks the ELF shape
# it depends on before it returns.
do_dl() {
        do_dyn
        # the checks below grep readelf's English wording ("Requesting
        # program interpreter: ..."): a localised binutils (fr_FR, ...)
        # translates it and a perfectly good link reads as malformed
        export LC_ALL=C
        CC=$PREFIX/bin/x86_64-prismos-gcc
        LD=$PREFIX/bin/x86_64-prismos-ld
        READELF=$PREFIX/bin/x86_64-prismos-readelf
        GCCINC=$($CC -print-file-name=include)
        LIBGCC=$($CC -print-libgcc-file-name)
        SRCDIR=$REPO/usr/ports/toolchain/dltest
        OUTDIR=$REPO/build/usr/bin-mlibc-dyn
        mkdir -p "$OUTDIR"
        CFLAGS="-O2 -Wall -Wextra -ffreestanding -fno-stack-protector \
                -fno-asynchronous-unwind-tables -fno-math-errno \
                -nostdinc -isystem $GCCINC -isystem $SYSROOT/usr/include"

        say dl "compiling the plug-in (-fPIC) and the host (-fPIE)"
        $CC -c "$SRCDIR/dlplug.c" -o "$OUTDIR/dlplug.o" $CFLAGS -fPIC
        $CC -c "$SRCDIR/dltest.c" -o "$OUTDIR/dltest.o" $CFLAGS -fPIE

        say dl "linking libdlplug.so (-shared, DT_NEEDED libc.so, -z now)"
        $LD -m elf_x86_64 -shared -z now -z max-page-size=4096 \
              -z separate-code -z noexecstack -z norelro \
              -soname libdlplug.so -o "$OUTDIR/libdlplug.so" \
              "$OUTDIR/dlplug.o" \
              -L"$SYSROOT/usr/lib" -rpath-link "$SYSROOT/usr/lib" -lc "$LIBGCC"

        say dl "linking dltest (dynamic PIE, --export-dynamic)"
        CRTBEGIN=$($CC -print-file-name=crtbeginS.o)
        CRTEND=$($CC -print-file-name=crtendS.o)
        $LD -m elf_x86_64 -pie --export-dynamic \
              --dynamic-linker /lib/ld.so -z now -z separate-code \
              -z max-page-size=4096 -z noexecstack -z norelro -e _start \
              -o "$OUTDIR/dltest" \
              "$SYSROOT/usr/lib/Scrt1.o" "$SYSROOT/usr/lib/crti.o" \
              "$CRTBEGIN" "$OUTDIR/dltest.o" \
              -L"$SYSROOT/usr/lib" -rpath-link "$SYSROOT/usr/lib" -lc "$LIBGCC" \
              "$CRTEND" "$SYSROOT/usr/lib/crtn.o"

        # The shape the run depends on: a missing piece here is a link-time
        # answer, not a boot-time mystery.
        fail=0
        need() { # description command...
                d=$1; shift
                if ! "$@" >/dev/null 2>&1; then say dl "FAIL: $d"; fail=1; fi
        }
        hdrs=$($READELF -lW "$OUTDIR/dltest")
        dyns=$($READELF -dW "$OUTDIR/dltest")
        psyms=$($READELF -dW "$OUTDIR/libdlplug.so")
        need "dltest has PT_INTERP /lib/ld.so" \
                sh -c "echo \"\$1\" | grep -q 'Requesting program interpreter: /lib/ld.so'" _ "$hdrs"
        need "dltest needs libc.so" \
                sh -c "echo \"\$1\" | grep -q 'NEEDED.*libc.so'" _ "$dyns"
        need "dltest exports dltest_host_hook (--export-dynamic)" \
                sh -c "$READELF --dyn-syms -W \"$OUTDIR/dltest\" | grep -q ' dltest_host_hook\$'"
        need "libdlplug.so is a DSO with SONAME libdlplug.so" \
                sh -c "echo \"\$1\" | grep -q 'SONAME.*libdlplug.so'" _ "$psyms"
        need "libdlplug.so needs libc.so" \
                sh -c "echo \"\$1\" | grep -q 'NEEDED.*libc.so'" _ "$psyms"
        need "libdlplug.so has no text relocations" \
                sh -c "! echo \"\$1\" | grep -q TEXTREL" _ "$psyms"
        for s in dlplug_add dlplug_answer dlplug_ctor_ran dlplug_strlen \
                 dlplug_call_host dlplug_tls_bump dlplug_ops; do
                need "libdlplug.so exports $s" \
                        sh -c "$READELF --dyn-syms -W \"$OUTDIR/libdlplug.so\" | grep -q ' $s\$'"
        done
        for s in dlopen dlsym dlclose dlerror dladdr; do
                need "libc.so exports $s" \
                        sh -c "$READELF --dyn-syms -W \"$SYSROOT/usr/lib/libc.so\" | grep -q ' $s\$'"
        done
        for s in __dlapi_open __dlapi_resolve __dlapi_close __dlapi_error; do
                need "ld.so exports $s" \
                        sh -c "$READELF --dyn-syms -W \"$SYSROOT/usr/lib/ld.so\" | grep -q ' $s\$'"
        done
        [ "$fail" -eq 0 ] || { say dl "the dlopen proof is malformed"; exit 1; }
        say dl "build/usr/bin-mlibc-dyn/{dltest,libdlplug.so} ok"
}

# ---- stage: dynverify ---------------------------------------------------------
# The dynamic-linking verification (verify.sh's dyn mode): the loader's own
# checks on the executable (PT_INTERP, DT_NEEDED, BIND_NOW, the PLT), the
# rtld's shape (self-contained ET_DYN, RELATIVE-only relocations) and its
# syscall diet under disassembly, and libc.so's exports.
do_dynverify() {
        sh "$REPO/usr/ports/toolchain/verify.sh" "$REPO/build/usr/bin-mlibc-dyn/hello" "$SYSROOT" dyn
}

case "$STAGE" in
        all)    do_fetch; do_binutils; do_gcc; do_mlibc; do_hello; do_verify; do_dyn; do_dynverify ;;
        fetch)    do_fetch ;;
        binutils) do_binutils ;;
        gcc)      do_gcc ;;
        mlibc)    do_mlibc ;;
        hello)    do_hello ;;
        verify)   do_verify ;;
        dynlib)   do_dynlib ;;
        dyn)      do_dyn ;;
        dl)       do_dl ;;
        dynverify) do_dynverify ;;
        *) echo "unknown stage: $STAGE (try: list)" >&2; exit 2 ;;
esac