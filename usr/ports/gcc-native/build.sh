#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# Phase 5.2 -- native gcc: `cc1`, `cc1plus`, `gcc` and `g++` as PrismOS
# programs, so that the target compiles C and C++ itself.  Phase 5.1 gave it
# `as` and `ld`; with this one a source file goes all the way to a running
# program on PrismOS alone (tests/dev_test.py, `make devtest`).
#
#   cross-built, host = target = x86_64-prismos, build = this machine
#                 the same plain cross compile as ports/binutils (a "cross
#                 native" build: the compiler runs on the target and
#                 produces code for it).  The tree is the one
#                 ports/toolchain already fetched and patched for the
#                 triplet (gcc 14.2.0 + gmp / mpfr / mpc symlinked in), so
#                 nothing is downloaded twice and the compiler on the target
#                 speaks exactly the ABI of the cross compiler that built
#                 the sysroot (the patch's i386/prismos.h, the posix thread
#                 model, __cxa_atexit).
#   all-gcc       only the compiler proper is built: xgcc / xg++ (the
#                 drivers), cc1, cc1plus, collect2, cpp.  The target
#                 runtime (libgcc, crtbegin/crtend, libstdc++) is NOT
#                 rebuilt: it already exists, cross-built, in the sysroot,
#                 and phase 4.5's dev image embeds it where the native
#                 driver looks (/usr/lib/gcc/x86_64-prismos/<ver>).
#   the sysroot is "/"
#                 configured --prefix=/usr, no --with-sysroot: on the
#                 target the standard places ARE the sysroot -- headers in
#                 /usr/include, C++ headers in /usr/include/c++/<ver>, the
#                 crt sandwich and libc.a in /usr/lib, libgcc in
#                 /usr/lib/gcc/x86_64-prismos/<ver>, cc1 and friends in
#                 /usr/libexec/gcc/x86_64-prismos/<ver>, `as` and `ld` in
#                 /usr/bin.  --with-as / --with-ld point at the cross
#                 binutils at configure time (configure RUNS the assembler
#                 to learn its features, and a PrismOS binary cannot run
#                 here); the defaults baked into the compiler are then
#                 rewritten to /usr/bin/as and /usr/bin/ld.
#
# The compiler is a C++ program (gcc 14 is written in C++), so two drivers
# answer to the names configure and make look for:
#   prism-cc      ports/binutils's driver (phase 4.1: the do_prog flag set,
#                 the static-PIE sandwich the loader expects), regenerated
#                 by that port's `cc` stage
#   prism-c++     this port's: compiles with the cross g++ against the
#                 sysroot's libstdc++ headers, links the same sandwich with
#                 libstdc++.a and the static unwinder (libgcc_eh.a) in the
#                 library group.  The host compilers are built
#                 -fno-exceptions -fno-rtti by gcc's own configure; the
#                 runtime is needed for operator new / delete and the
#                 pure-virtual stub.
# gmp, mpfr and mpc, built in-tree for the target, carry their own old
# config.sub copies: the `prep` stage replaces each with the taught one
# from gcc's top level (idempotent), the way ports/userland teaches its
# packages.
#
# Usage:
#   sh ports/gcc-native/build.sh               # every stage, in order
#   sh ports/gcc-native/build.sh stage <name>  # one stage
#   sh ports/gcc-native/build.sh list
#
# On PrismOS (usr/ports/toolchain/native.sh first) the same recipe builds the
# compiler with the one of the dev image, and one more stage, `runtime`, has
# the new compiler build libgcc, crtbegin/crtend and libstdc++: there build,
# host and target are the same, so what usr/ports/libstdcxx builds a second
# gcc for on Linux comes out of this one (build/gcc-runtime-out).
#
# Environment / flags:
#   --prefix <dir>    toolchain prefix (default build/toolchain/usr)
#   --src <dir>       sources directory (default build/toolchain-src,
#                     shared with ports/toolchain and ports/binutils)
#   --jobs <n>        parallel jobs (default nproc, capped at 8)
#   GCC_VER           default 14.2.0
#   GCC_HOST_CFLAGS   optimisation of the compiler itself (default -O2).
#                     The loader maps a program in a 64 MiB window
#                     (elf.rs: MAX_IMAGE_SPAN); the stage refuses a
#                     binary above it -- -Os is the first remedy.
#   MAX_STAGED        sanity ceiling of a staged file (default 48 MiB)
#
# Requirements: whatever `make cxx` already needed -- the real cross gcc
# (not the bootstrap wrappers: a C++ compiler is needed), the sysroot with
# libc.a, libstdc++ and libgcc -- plus `make binutils` (the cross as / ld /
# strip and the prism-cc driver).  Host tools: a C++ compiler, make, and
# bison, flex, m4, perl-free (gcc's tarball ships its generated files).
#
# Outputs, all under build/gcc-native-out:
#   usr/bin/{gcc,g++,cpp,cc,c++,x86_64-prismos-*}   the drivers
#   usr/libexec/gcc/x86_64-prismos/<ver>/{cc1,cc1plus,collect2}
#   usr/lib/gcc/x86_64-prismos/<ver>/include/       gcc's own headers
#   usr/share/prismos/selfhost/hello-gcc.c, hello-gxx.cpp   phase 5.2's proof
# which devroot.sh merges into the dev image.
set -e

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
PREFIX=$REPO/build/toolchain/usr
SYSROOT=$PREFIX/x86_64-prismos
SRC=$REPO/build/toolchain-src
WORK=$REPO/build/gcc-native
OUT=$REPO/build/gcc-native-out
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8
GCC_VER=${GCC_VER:-14.2.0}
GMP_VER=${GMP_VER:-6.3.0}
MPFR_VER=${MPFR_VER:-4.2.1}
MPC_VER=${MPC_VER:-1.3.1}
GCC_HOST_CFLAGS=${GCC_HOST_CFLAGS:--O2}
MAX_STAGED=${MAX_STAGED:-50331648}
# elf.rs: MAX_IMAGE_SPAN, the window the loader maps a program in.
MAX_IMAGE_SPAN=${MAX_IMAGE_SPAN:-67108864}
SELFHOST=$REPO/usr/ports/gcc-native/selfhost
STAGE=all

while [ $# -gt 0 ]; do
        case "$1" in
        --prefix) PREFIX=$2; SYSROOT=$2/x86_64-prismos; shift 2 ;;
        --src)    SRC=$2; shift 2 ;;
        --jobs)   JOBS=$2; shift 2 ;;
        stage)    STAGE=$2; shift 2 ;;
        list)     echo "fetch prep cc configure build stage runtime verify"; exit 0 ;;
        *) echo "usage: $0 [--prefix dir] [--src dir] [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
        esac
done

# gcc's Makefile runs the CROSS compiler by name where the freshly built
# xgcc cannot run here (host != build): `x86_64-prismos-gcc -dumpspecs` for
# the specs file, among others.  The cross tools must be on PATH.
PATH="$PREFIX/bin:$PATH"
export PATH

say()  { printf '[gcc-native/%s] %s\n' "$1" "$2"; }
fail() { printf 'ports/gcc-native: %s\n' "$*" >&2; exit 1; }

PRISMOS=
if [ "$(uname -s)" = PrismOS ]; then
        PRISMOS=1
        # /tmp holds 16 MiB: less than the assembly of insn-recog.cc
        mkdir -p "$WORK/tmp"
        export TMPDIR="$WORK/tmp"
        # the disassembly of cc1 was checked where it was cross-built
        export PRISM_SKIP_SYSCALL_CHECK=1
fi

GCCSRC=$SRC/gcc-$GCC_VER
RUNTIME=$REPO/build/gcc-runtime-out
CROSS_GCC=$PREFIX/bin/x86_64-prismos-gcc
CROSS_GXX=$PREFIX/bin/x86_64-prismos-g++

# ---- preconditions ------------------------------------------------------------
need_toolchain() {
        [ -x "$CROSS_GCC" ] && [ -x "$CROSS_GXX" ] \
                || fail "no cross gcc / g++ in $PREFIX/bin -- run \`make cxx\` first"
        head -2 "$CROSS_GCC" | grep -q 'bootstrap wrapper' \
                && fail "$CROSS_GCC is a bootstrap wrapper: a C++ compiler needs the real cross gcc (\`sh ports/toolchain/build.sh stage gcc\`, \`make cxx\`)"
        [ -f "$SYSROOT/usr/lib/libc.a" ] || fail "no libc.a in the sysroot -- run \`make mlibc\` first"
        for t in as ld ar ranlib strip; do
                [ -x "$PREFIX/bin/x86_64-prismos-$t" ] || fail "no cross $t in $PREFIX/bin -- run \`make binutils\` / \`make mlibc\` first"
        done
}

# cxx_include_dir / cxx_lib -- where the cross libstdc++ put its headers and
# its static archive (the same search devroot.sh does).
cxx_include_root() {
        for d in "$SYSROOT/usr/include/c++" "$SYSROOT/include/c++" "$PREFIX/include/c++"; do
                [ -d "$d" ] && { echo "$d"; return 0; }
        done
        return 1
}
cxx_static_lib() {
        for d in "$SYSROOT/usr/lib" "$PREFIX/$TARGET_DUMMY" "$SYSROOT/lib" \
                 "$(dirname "$($CROSS_GCC -print-libgcc-file-name)")" \
                 "$(dirname "$($CROSS_GCC -print-libgcc-file-name)")/.."; do
                [ -f "$d/libstdc++.a" ] && { echo "$d/libstdc++.a"; return 0; }
        done
        return 1
}
TARGET_DUMMY=x86_64-prismos/lib

# ---- stage: fetch -------------------------------------------------------------
# The sources are ports/toolchain's: its `fetch` stage downloads the
# tarballs, symlinks gmp / mpfr / mpc into the gcc tree and applies the
# triplet patch (idempotently).  Nothing to add here.
do_fetch() {
        if [ ! -d "$GCCSRC" ] || [ ! -e "$GCCSRC/gmp" ] || [ ! -e "$GCCSRC/mpfr" ] || [ ! -e "$GCCSRC/mpc" ]; then
                say fetch "gcc-$GCC_VER and prerequisites: ports/toolchain/build.sh stage fetch"
                FETCH_NO_BINUTILS=1 sh "$REPO/usr/ports/toolchain/build.sh" --src "$SRC" stage fetch
        fi
        [ -f "$GCCSRC/gcc/config/i386/prismos.h" ] \
                || fail "$GCCSRC is not patched for x86_64-prismos (gcc/config/i386/prismos.h missing)"
        say fetch "gcc-$GCC_VER ready in $GCCSRC (patched for x86_64-prismos)"
}

# ---- stage: prep --------------------------------------------------------------
# gmp / mpfr / mpc are configured by the top level with --host=x86_64-prismos
# and each runs ITS OWN config.sub, an older copy that rejects the "prismos"
# OS word.  Every config.sub below the three trees is replaced by the one
# the triplet patch taught (the newest, backward-compatible), config.guess
# alongside it.  A copy is only made when the file differs, so re-running
# is free.
do_prep() {
        [ -d "$GCCSRC" ] || do_fetch
        grep -q 'prismos' "$GCCSRC/config.sub" \
                || fail "$GCCSRC/config.sub does not know prismos (patch not applied)"
        n=0
        for tree in "$SRC/gmp-$GMP_VER" "$SRC/mpfr-$MPFR_VER" "$SRC/mpc-$MPC_VER"; do
                [ -d "$tree" ] || fail "$tree missing (run the fetch stage)"
                for sub in $(find "$tree" -name config.sub); do
                        cmp -s "$GCCSRC/config.sub" "$sub" || { cp "$GCCSRC/config.sub" "$sub"; n=$((n + 1)); }
                done
                for g in $(find "$tree" -name config.guess); do
                        cmp -s "$GCCSRC/config.guess" "$g" || cp "$GCCSRC/config.guess" "$g"
                done
        done
        # gcc's configure (the driver's -lgcc_s) and, for the runtime stage, libstdc++'s
        python3 -I "$REPO/usr/ports/libstdcxx/prep.py" "$GCCSRC"
        say prep "config.sub taught x86_64-prismos in gmp / mpfr / mpc ($n files updated)"
}

# ---- stage: cc ----------------------------------------------------------------
# prism-cc comes from ports/binutils (its `cc` stage writes it, resolving
# its own paths at run time); prism-c++ is this port's wrapper around it.
do_cc() {
        need_toolchain
        mkdir -p "$WORK"
        sh "$REPO/usr/ports/binutils/build.sh" --prefix "$PREFIX" --src "$SRC" stage cc
        cp "$REPO/build/binutils-native/prism-cc" "$WORK/prism-cc"
        cat > "$WORK/prism-c++" <<'EOF'
#!/bin/sh
# prism-c++ -- the C++ compiler driver of phase 5.2 (generated by
# ports/gcc-native/build.sh): gcc's configure and make talk to it as CXX.
#   compile / preprocess / -M...:  the cross g++, the sysroot's C++
#                  headers, no -ffreestanding (libstdc++'s headers turn
#                  hosted-only parts off under it)
#   link:          every C++ source argument is compiled to a temporary
#                  object, then ports/binutils's prism-cc links the
#                  static-PIE sandwich with libstdc++.a and the static
#                  unwinder in its library group (PRISM_CC_PRE_LIBS, ahead of libc.a)
set -e
HERE=$(cd "$(dirname "$0")" && pwd)
REPO=$(cd "$HERE/../.." && pwd)
PREFIX=$REPO/build/toolchain/usr
SYSROOT=$PREFIX/x86_64-prismos
CXXRAW=$PREFIX/bin/x86_64-prismos-g++
CCRAW=$PREFIX/bin/x86_64-prismos-gcc
GCCINC=$($CCRAW -print-file-name=include)
LIBGCC=$($CCRAW -print-libgcc-file-name)
GCCDIR=$(dirname "$LIBGCC")
BASE="-O2 -fPIE -fno-stack-protector -fno-asynchronous-unwind-tables -fno-math-errno"

CXXROOT=
for d in "$SYSROOT/usr/include/c++" "$SYSROOT/include/c++" "$PREFIX/include/c++"; do
        [ -d "$d" ] && { CXXROOT=$d; break; }
done
[ -n "$CXXROOT" ] || { echo "prism-c++: no libstdc++ headers under the sysroot (make cxx)" >&2; exit 1; }
CXXVER=$(ls "$CXXROOT" | head -1)
CXXINC=$CXXROOT/$CXXVER
INCS="-nostdinc -nostdinc++ -isystem $CXXINC -isystem $CXXINC/x86_64-prismos -isystem $GCCINC -isystem $SYSROOT/usr/include"

STDCXX=
for d in "$SYSROOT/usr/lib" "$SYSROOT/lib" "$PREFIX/x86_64-prismos/lib" "$GCCDIR" "$GCCDIR/.."; do
        [ -f "$d/libstdc++.a" ] && { STDCXX=$d/libstdc++.a; break; }
done
EH=
[ -f "$GCCDIR/libgcc_eh.a" ] && EH=$GCCDIR/libgcc_eh.a

compile() {
        # The loader runs PIE only: gcc's own Makefile asks for -fno-PIE /
        # -no-pie on some tools (--enable-default-pie); ignore it.
        n=$#
        while [ $n -gt 0 ]; do
                a=$1; shift
                case "$a" in
                -fno-PIE|-fno-pie|-no-pie) ;;
                *) set -- "$@" "$a" ;;
                esac
                n=$((n - 1))
        done
        exec "$CXXRAW" $BASE $INCS "$@"
}

case " $* " in
*" -E "*|*" -M"*|*" -c "*) compile "$@" ;;
esac

# ---- link: C++ sources first become objects ----
[ -n "$STDCXX" ] || { echo "prism-c++: no libstdc++.a in the sysroot (the port must build the static archive)" >&2; exit 1; }
args=
tmps=
for a in "$@"; do
        case "$a" in
        *.cc|*.cpp|*.cxx|*.C)
                # prism-cc only takes *.o as objects: give the temporary the suffix
                o=$(mktemp "$HERE/prism-c++.XXXXXX")
                mv "$o" "$o.o"
                o=$o.o
                if ! "$CXXRAW" $BASE $INCS -c "$a" -o "$o"; then rm -f "$o" $tmps; exit 1; fi
                tmps="$tmps $o"; args="$args $o" ;;
        *) args="$args $a" ;;
        esac
done
rc=0
# libstdc++ BEFORE libc.a in the link group: mlibc's cxxabi.o defines an
# operator delete that panics ("delete expressions cannot be used in
# mlibc"), and the first archive scanned wins the symbol.
PRISM_CC_PRE_LIBS="$STDCXX $EH" "$HERE/prism-cc" $args || rc=$?
rm -f $tmps
exit $rc
EOF
        chmod +x "$WORK/prism-cc" "$WORK/prism-c++"
        say cc "$WORK/prism-cc, $WORK/prism-c++ (libstdc++.a: $(cxx_static_lib || echo 'NOT FOUND -- make cxx must build the static archive'))"
}

# ---- stage: configure ---------------------------------------------------------
# build = this machine, host = target = x86_64-prismos.  Choices:
#   --enable-languages=c,c++        cc1 and cc1plus
#   --disable-bootstrap             no three-stage build (and the stages
#                                   could not run on the build machine)
#   --enable-shared=libgcc          the DRIVER's half of the shared libgcc: the
#                                   cross gcc was configured with --enable-shared
#                                   and its specs link -lgcc_s; with --disable-shared
#                                   the native driver would link no unwinder at all
#                                   (-lgcc only) and every C++ link would end in
#                                   undefined _Unwind_*.  libtool-based host
#                                   libraries (gmp, mpfr, mpc) only match their
#                                   own package name and stay static.
#   --disable-lto --disable-plugin  no lto1, no dlopen'ed plug-ins: the
#                                   compiler is a static PIE
#   --disable-libcc1 --disable-libsanitizer --disable-libgomp ...
#                                   target libraries the sysroot has no use
#                                   for (only all-gcc is built anyway)
#   --disable-multilib --disable-nls --disable-werror --disable-fixincludes
#                                   as for the cross compiler (mlibc's
#                                   headers need no fixing)
#   --enable-threads=posix          the model the cross compiler chose
#   --with-native-system-header-dir=/usr/include
#   --with-gxx-include-dir=/usr/include/c++/<ver>
#                                   where phase 4.5's dev image puts the
#                                   headers
#   --enable-default-pie            the loader runs position-independent
#                                   executables only
# CC_FOR_BUILD / CXX_FOR_BUILD are the host's own compilers: gcc builds its
# generators (genattrtab, genautomata ...) with them and runs them here.
do_configure() {
        need_toolchain
        [ -d "$GCCSRC" ] || do_fetch
        do_prep
        [ -x "$WORK/prism-c++" ] || do_cc
        cxx_static_lib >/dev/null || fail "no static libstdc++.a in the sysroot: ports/libstdcxx must install it (--enable-static)"
        cxx_include_root >/dev/null || fail "no libstdc++ headers in the sysroot (run \`make cxx\`)"
        rm -rf "$WORK/obj"
        mkdir -p "$WORK/obj"
        cd "$WORK/obj"
        say configure "--host=x86_64-prismos --target=x86_64-prismos"
        BUILD=$(sh "$REPO/usr/ports/toolchain/guess.sh" "$GCCSRC/config.guess")
        shared=--enable-shared=libgcc
        if [ -n "$PRISMOS" ]; then
                CC_FOR_BUILD=$WORK/prism-cc CXX_FOR_BUILD=$WORK/prism-c++
                # for the runtime stage, what usr/ports/libstdcxx says and why
                shared="--enable-shared --enable-clocale=generic --enable-libstdcxx-time=yes --disable-libstdcxx-backtrace"
                export CFLAGS_FOR_TARGET="-O2 -g0" CXXFLAGS_FOR_TARGET="-O2 -g0"
                export LDFLAGS_FOR_TARGET="-Wl,-z,max-page-size=4096 -Wl,-z,separate-code -Wl,-z,noexecstack -Wl,-z,norelro -Wl,-rpath-link,$SYSROOT/usr/lib -Wl,--as-needed"
        fi
        # shellcheck disable=SC2086
        env CC="$WORK/prism-cc" CXX="$WORK/prism-c++" \
            CC_FOR_BUILD="${CC_FOR_BUILD:-gcc -std=gnu17}" CXX_FOR_BUILD="${CXX_FOR_BUILD:-g++ -std=gnu++17}" \
            AR="$PREFIX/bin/x86_64-prismos-ar" \
            RANLIB="$PREFIX/bin/x86_64-prismos-ranlib" \
            STRIP="$PREFIX/bin/x86_64-prismos-strip" \
            CFLAGS="$GCC_HOST_CFLAGS" CXXFLAGS="$GCC_HOST_CFLAGS" \
            LDFLAGS="" \
        "$GCCSRC/configure" \
                --build="$BUILD" \
                --host=x86_64-prismos \
                --target=x86_64-prismos \
                --prefix=/usr \
                --with-as="$PREFIX/bin/x86_64-prismos-as" \
                --with-ld="$PREFIX/bin/x86_64-prismos-ld" \
                --with-native-system-header-dir=/usr/include \
                --with-gxx-include-dir=/usr/include/c++/$GCC_VER \
                --enable-languages=c,c++ \
                --enable-threads=posix --enable-__cxa_atexit \
                --enable-default-pie \
                --disable-bootstrap --disable-multilib --disable-nls \
                --disable-werror --disable-fixincludes $shared \
                --disable-lto --disable-plugin --disable-libcc1 \
                --disable-libsanitizer --disable-libquadmath --disable-libgomp \
                --disable-libitm --disable-libatomic --disable-libssp \
                --disable-libvtv --disable-libstdcxx-pch \
                --enable-checking=release \
                --with-pkgversion="PrismOS native" \
                > "$WORK/configure.log" 2>&1 \
                || { tail -40 "$WORK/configure.log"; exit 1; }
        # The assembler and linker the configure run executed are the CROSS
        # ones (a PrismOS binary cannot run here); what the compiler on the
        # target must default to are the ones in its own /usr/bin.
        # The top-level configure only configures the host libraries (gmp,
        # mpfr, mpc, libiberty ...); gcc/ itself is configured later, by
        # make, so gcc/auto-host.h does not exist yet.  Configure it now.
        say configure "make configure-gcc (creates gcc/auto-host.h)"
        make MAKEINFO=true configure-gcc > "$WORK/configure-gcc.log" 2>&1 \
                || { tail -40 "$WORK/configure-gcc.log"; exit 1; }
        h=gcc/auto-host.h
        [ -f "$h" ] || fail "$WORK/obj/$h still missing after configure-gcc (log: $WORK/configure-gcc.log)"
        if grep -q 'define DEFAULT_ASSEMBLER' "$h"; then
                sed -i "s|^\(#define DEFAULT_ASSEMBLER \).*|\1\"/usr/bin/as\"|" "$h"
        else
                say configure "no DEFAULT_ASSEMBLER in $h: the driver will search /usr/bin and PATH for as"
        fi
        if grep -q 'define DEFAULT_LINKER' "$h"; then
                sed -i "s|^\(#define DEFAULT_LINKER \).*|\1\"/usr/bin/ld\"|" "$h"
        else
                say configure "no DEFAULT_LINKER in $h: the driver will search /usr/bin and PATH for ld"
        fi
        if grep -q "$PREFIX" "$h"; then
                fail "a build-machine path ($PREFIX) is still baked into $h"
        fi
        say configure "done (log: $WORK/configure.log)"
}

# ---- stage: build -------------------------------------------------------------
# all-gcc: the drivers, cc1, cc1plus, collect2, cpp and what they need
# (libiberty, libcpp, libdecnumber, libbacktrace, zlib, gmp, mpfr, mpc in
# their host and build flavours).  MAKEINFO=true: no documentation.
do_build() {
        need_toolchain
        [ -f "$WORK/obj/Makefile" ] || do_configure
        cd "$WORK/obj"
        say build "make -j$JOBS all-gcc (the long one: cc1plus alone is minutes of a fast machine)"
        make -j"$JOBS" MAKEINFO=true all-gcc > "$WORK/build.log" 2>&1 \
                || {
                        # the real error is rarely in the last lines under -j
                        echo "---- first errors in $WORK/build.log ----" >&2
                        grep -n -B3 -A6 -E '(^|[^a-z])(error|Error [0-9]|fatal)|\*\*\*|cannot|undefined reference' "$WORK/build.log" | head -60 >&2
                        echo "---- last lines ----" >&2
                        tail -15 "$WORK/build.log" >&2
                        exit 1
                }
        for t in cc1 cc1plus collect2 xgcc; do
                [ -f "gcc/$t" ] || fail "gcc/$t missing after the build (log: $WORK/build.log)"
        done
        say build "cc1, cc1plus, xgcc, collect2 built (gcc/ in $WORK/obj)"
}

# span file -- the loader's window: highest PT_LOAD end minus lowest start
# (elf.rs refuses more than MAX_IMAGE_SPAN).
span() {
        "$PREFIX/bin/x86_64-prismos-readelf" -lW "$1" | awk '$1 == "LOAD" { print $3, $6 }' | {
                lo= hi=0
                while read -r at size; do
                        [ -n "$lo" ] && [ $((at)) -ge "$lo" ] || lo=$((at))
                        [ $((at + size)) -le "$hi" ] || hi=$((at + size))
                done
                echo $((hi - lo))
        }
}

# ---- stage: stage -------------------------------------------------------------
# make install-gcc into a scratch DESTDIR (the paths are the target's:
# /usr/bin, /usr/libexec/gcc/..., /usr/lib/gcc/...), then strip every
# program with the cross strip and hold each to the size and span ceilings.
do_stage() {
        do_build
        cd "$WORK/obj"
        rm -rf "$WORK/dest" "$OUT"
        mkdir -p "$WORK/dest" "$OUT"
        say stage "make install-gcc DESTDIR=$WORK/dest"
        make MAKEINFO=true DESTDIR="$WORK/dest" install-gcc > "$WORK/install.log" 2>&1 \
                || { tail -40 "$WORK/install.log"; exit 1; }
        cp -a "$WORK/dest/usr" "$OUT/usr"
        # the names a user types: cc and c++ next to gcc and g++, cpp too
        for pair in gcc:cc g++:c++; do
                real=${pair%%:*}; alias=${pair##*:}
                [ -e "$OUT/usr/bin/$real" ] || fail "install-gcc left no /usr/bin/$real"
                [ -e "$OUT/usr/bin/$alias" ] || ln -s "$real" "$OUT/usr/bin/$alias"
        done
        # no documentation, no man pages, no locale files, no gcov / plugin leftovers
        rm -rf "$OUT/usr/share/man" "$OUT/usr/share/info" "$OUT/usr/share/locale" \
               "$OUT/usr/share/gcc-$GCC_VER" "$OUT/usr/lib/gcc/x86_64-prismos/$GCC_VER/plugin"
        # the ELF programs, stripped (symlinks and scripts are left alone)
        STRIP=$PREFIX/bin/x86_64-prismos-strip
        for f in $(find "$OUT/usr" -type f); do
                head -c 4 "$f" | grep -q 'ELF' || continue
                say stage "stripping ${f#$OUT/}"
                "$STRIP" --strip-all "$f"
                size=$(wc -c < "$f")
                [ "$size" -le "$MAX_STAGED" ] || fail "${f#$OUT/} is $size bytes stripped, over MAX_STAGED ($MAX_STAGED)"
                sp=$(span "$f")
                [ "$sp" -le "$MAX_IMAGE_SPAN" ] || fail "${f#$OUT/} spans $sp bytes, over the loader's $MAX_IMAGE_SPAN-byte window -- rebuild with GCC_HOST_CFLAGS=-Os"
        done
        for p in cc1 cc1plus collect2; do
                [ -f "$OUT/usr/libexec/gcc/x86_64-prismos/$GCC_VER/$p" ] || fail "install-gcc left no libexec/.../$p"
        done
        # This build saw no C library headers, so its limits.h does not go on to
        # the library's: no PATH_MAX, no SSIZE_MAX.  The cross gcc's does.
        inc=$(dirname "$("$PREFIX/bin/x86_64-prismos-gcc" -print-libgcc-file-name)")/include
        cp "$inc/limits.h" "$inc/syslimits.h" "$OUT/usr/lib/gcc/x86_64-prismos/$GCC_VER/include/"
        do_selfhost
        say stage "$OUT/usr: $(du -sk "$OUT/usr" | cut -f1) KiB"
}

# ---- stage: selfhost ----------------------------------------------------------
# Phase 5.2's proof inputs: a C program and a C++ program for the target's
# own gcc / g++ (their messages are not in the typed commands, so seeing them
# on the console means the compiled program really ran).
do_selfhost() {
        d=$OUT/usr/share/prismos/selfhost
        mkdir -p "$d"
        cp "$SELFHOST/hello-gcc.c" "$SELFHOST/hello-gxx.cpp" "$d/"
        say selfhost "$d: $(ls "$d" | tr '\n' ' ')"
}

# ---- stage: runtime (on PrismOS) ----------------------------------------------
# libgcc, crtbegin/crtend and libstdc++, by the compiler just built.
do_runtime() {
        [ -n "$PRISMOS" ] || { say runtime "on PrismOS only: here usr/ports/libstdcxx builds it"; return 0; }
        do_build
        cd "$WORK/obj"
        # configure tries thread-local storage in a -static program too.  The
        # new xgcc links it at a fixed address, which the kernel does not load
        # (the installed gcc has tools/gcc-specs.sh's specs): it would say no,
        # and libstdc++ would lose std::call_once's symbols
        export gcc_cv_have_tls=yes
        say runtime "make -j$JOBS all-target-libgcc all-target-libstdc++-v3"
        make -j"$JOBS" MAKEINFO=true all-target-libgcc all-target-libstdc++-v3 > "$WORK/runtime.log" 2>&1 \
                || { grep -n -B3 -A6 -E 'error:|\*\*\*|undefined reference' "$WORK/runtime.log" | head -60; fail "runtime (log: $WORK/runtime.log)"; }
        rm -rf "$RUNTIME"; mkdir -p "$RUNTIME"
        make MAKEINFO=true DESTDIR="$RUNTIME" install-target-libgcc install-target-libstdc++-v3 > "$WORK/runtime-install.log" 2>&1 \
                || { tail -40 "$WORK/runtime-install.log"; exit 1; }
        find "$RUNTIME" -name '*.so.*' -type f ! -name '*.py' -exec "$PREFIX/bin/x86_64-prismos-strip" --strip-unneeded {} +
        for f in libgcc.a libgcc_eh.a crtbeginS.o crtendS.o libgcc_s.so.1 libstdc++.so.6 libstdc++.a; do
                [ -n "$(find "$RUNTIME" -name $f)" ] || fail "the runtime has no $f"
        done
        # a C++ library that brings no libgcc_s of its own would find no unwinder
        LC_ALL=C "$PREFIX/bin/x86_64-prismos-readelf" -dW "$(find "$RUNTIME" -name libstdc++.so.6)" | grep -q 'NEEDED.*libgcc_s.so.1' \
                || fail "libstdc++.so.6 does not name libgcc_s.so.1"
        say runtime "$RUNTIME: $(du -sk "$RUNTIME" | cut -f1) KiB"
}

# ---- stage: verify ------------------------------------------------------------
# The loader's own checks (verify.sh's custom mode) on every unstripped
# program of the build tree, with the common core of calls every PrismOS
# program of the port makes (write read open close lseek stat fstat mmap
# fcntl ioctl arch_prctl getpid -- the numbers the binutils port's diet
# names).  What gcc adds -- fork / execve / waitpid / pipe, the driver's
# process management -- is proved by the QEMU run, not guessed here.
do_verify() {
        [ -f "$WORK/obj/gcc/cc1" ] || do_build
        diet="1 2 13 14 15 16 19 20 22 27 29 36"
        for t in xgcc cc1 cc1plus collect2; do
                say verify "verify.sh $t (loader contract + syscall diet)"
                PRISM_VERIFY_SYSCALLS="$diet" \
                PRISM_VERIFY_SYMBOLS="main" \
                sh "$REPO/usr/ports/toolchain/verify.sh" "$WORK/obj/gcc/$t" "$SYSROOT" custom
        done
        if [ -d "$OUT/usr" ]; then
                for f in $(find "$OUT/usr" -type f); do
                        head -c 4 "$f" | grep -q 'ELF' || continue
                        sp=$(span "$f")
                        [ "$sp" -le "$MAX_IMAGE_SPAN" ] \
                                && say verify "${f#$OUT/}: span $((sp / 1048576)) MiB <= $((MAX_IMAGE_SPAN / 1048576)) MiB" \
                                || fail "${f#$OUT/} spans $sp bytes, over the loader's window"
                done
        fi
}

case "$STAGE" in
        all)       do_fetch; do_prep; do_cc; do_configure; do_build; do_stage; do_runtime; do_verify ;;
        fetch)     do_fetch ;;
        prep)      do_prep ;;
        cc)        do_cc ;;
        configure) do_configure ;;
        build)     do_build ;;
        stage)     do_stage ;;
        selfhost)  do_selfhost ;;
        runtime)   do_runtime ;;
        verify)    do_verify ;;
        *) echo "unknown stage: $STAGE (try: list)" >&2; exit 2 ;;
esac
