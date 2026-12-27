#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# Phase 4.1 -- the binutils utilities as PrismOS programs: `ar`, `ranlib`,
# `strip`, `objdump`, `nm`, `readelf` and `objcopy`, cross-built for
# x86_64-prismos and installed into the image.  Phase 5.1 -- native binutils -- completes the set with the
# assembler `as` and the linker `ld`: the same tree, the same driver, the
# same triplet, so that PrismOS can assemble and link a program itself
# (stage `selfhost` stages the proof's inputs, see below).  The roadmap's
# words for 4.1, one by one:
#
#   complete binutils in the image
#                 the five utilities land in the image's /usr/bin as
#                 PrismOS executables -- the first real software the
#                 self-hosting phases (5.1 and on) will run on the target;
#                 `as` and `ld` joined them in phase 5.1 (same recipe)
#   cross-built   binutils 2.44, the same tree and the same triplet patch
#                 ports/toolchain already fetches, configured here with
#                 --host=x86_64-prismos --target=x86_64-prismos: host and
#                 target are PrismOS, build is the machine running this
#                 script -- a plain cross compile, the way SerenityOS builds
#                 its binutils for serenity
#   installed     staged (stripped, under the kernel's 4 MiB whole-file
#                 read) into build/binutils-out, then into the image's
#                 /usr/bin by the Makefile's root rule (`make root`)
#   used by the builds
#                 the port's own build runs on the cross binutils: AR and
#                 RANLIB archive libbfd / libopcodes / libsframe / zlib,
#                 the cross strip stages the five binaries; and verify.sh
#                 (phase 4.1's wiring) disassembles every program it
#                 checks with the prefixed objdump / nm / readelf when the
#                 toolchain has them
#
# The one addition to binutils' own build is `prism-cc`, a mini driver that
# answers to the compiler name configure looks for: it compiles through
# x86_64-prismos-gcc with the do_prog discipline (the mlibc sysroot's
# includes, the freestanding flag set every app builds with) and links the
# static-PIE sandwich the kernel's loader expects (Scrt1 / crti /
# crtbeginS / the objects / libc.a / crtendS / crtn, -z separate-code
# -z max-page-size=4096).  Both toolchain paths work unchanged: the
# bootstrap wrappers (the fast path, `make mlibc`) behind the same names,
# or build.sh's real cross tools.
#
# Usage:
#   sh ports/binutils/build.sh               # every stage, in order
#   sh ports/binutils/build.sh stage <name>  # one stage
#   sh ports/binutils/build.sh list
#
# Environment / flags:
#   --prefix <dir>    toolchain prefix (default build/toolchain/usr)
#   --src <dir>       sources directory (default build/toolchain-src,
#                     shared with ports/toolchain: the same tarball, the
#                     same patch, fetched once)
#   --jobs <n>        parallel jobs (default nproc, capped at 8)
#   BINUTILS_VER      default 2.44
#   MIRROR            default https://mirrors.kernel.org/gnu
#
# Requirements: whatever `make mlibc` already needed (the toolchain prefix
# with the mlibc sysroot), plus the binutils tarball (stage fetch).  The
# nine binaries (those of TOOLS) land in
# build/binutils-out, each one verified against the loader's contract by
# ports/toolchain/verify.sh; build/binutils-out/selfhost holds the inputs of
# phase 5.1's proof (an assembly source and a libc-linked object).
set -e

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
PREFIX=$REPO/build/toolchain/usr
SYSROOT=$PREFIX/x86_64-prismos
SRC=$REPO/build/toolchain-src
WORK=$REPO/build/binutils-native
OUT=$REPO/build/binutils-out
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8
BINUTILS_VER=${BINUTILS_VER:-2.44}
MIRROR=${MIRROR:-https://mirrors.kernel.org/gnu}
# The utilities, in image naming; the build tree's names differ (nm-new,
# strip-new -- the "objcopy and strip should be the same program" trick --
# and gas/as-new, ld/ld-new) so the map lives in one place.  as and ld are
# phase 5.1's: the native assembler and linker.
TOOLS="ar ranlib nm objdump strip as ld readelf objcopy"
BUILD_NAME_NM=nm-new
BUILD_NAME_STRIP=strip-new
BUILD_NAME_AS=gas/as-new
BUILD_NAME_LD=ld/ld-new
# Staged size ceiling (bytes).  The kernel's loader streams each PT_LOAD
# segment since phase 4.x (no more whole-file read), so the real bound is
# the 64 MiB image span (elf.rs: MAX_IMAGE_SPAN); the stage refuses
# anything above 16 MiB, far beyond what a stripped binutils tool weighs.
MAX_STAGED=${MAX_STAGED:-16777216}
SELFHOST=$REPO/usr/ports/binutils/selfhost
STAGE=all

while [ $# -gt 0 ]; do
        case "$1" in
        --prefix) PREFIX=$2; SYSROOT=$2/x86_64-prismos; shift 2 ;;
        --src)    SRC=$2; shift 2 ;;
        --jobs)   JOBS=$2; shift 2 ;;
        stage)    STAGE=$2; shift 2 ;;
        list)     echo "fetch cc configure build stage selfhost verify"; exit 0 ;;
        *) echo "usage: $0 [--prefix dir] [--src dir] [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
        esac
done

PATCHES=$REPO/usr/ports/toolchain/patches
say() { printf '[binutils/%s] %s\n' "$1" "$2"; }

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
        echo "ports/binutils: $f: the download failed or is not a tarball" >&2
        exit 1
}

# The toolchain has to be there first: the driver compiles through
# x86_64-prismos-gcc and the sandwich links libc.a out of the sysroot.
[ -x "$PREFIX/bin/x86_64-prismos-gcc" ] || {
        echo "ports/binutils: no toolchain in $PREFIX -- run \`make mlibc\` first" >&2
        exit 1
}
[ -f "$SYSROOT/usr/lib/libc.a" ] || {
        echo "ports/binutils: no libc.a in the sysroot -- run \`make mlibc\` first" >&2
        exit 1
}

# ---- stage: fetch -------------------------------------------------------------
# The same tarball and the same triplet patch ports/toolchain fetches for
# the cross tools: nothing is downloaded twice, and the sources know the
# x86_64-prismos triplet exactly the way build.sh left them.
do_fetch() {
        mkdir -p "$SRC"
        cd "$SRC"
        f=binutils-$BINUTILS_VER.tar.xz
        d=$f
        d=${d%.tar.*}
        if [ ! -f "$f" ]; then
                say fetch "$f"
                fetch_tar "$f" "$MIRROR/binutils/$f" "https://ftp.gnu.org/gnu/binutils/$f"
        elif [ ! -d "$d" ] && ! tar tf "$f" >/dev/null 2>&1; then
                say fetch "$f: not a readable tarball (a failed download saved an error page), refetching"
                rm -f "$f"
                say fetch "$f"
                fetch_tar "$f" "$MIRROR/binutils/$f" "https://ftp.gnu.org/gnu/binutils/$f"
        fi
        if [ ! -d "binutils-$BINUTILS_VER" ]; then
                say fetch "extracting $f"
                tar xf "$f"
        fi
        patch -d "$SRC/binutils-$BINUTILS_VER" -p1 -N --no-backup-if-mismatch \
                < "$PATCHES/binutils-$BINUTILS_VER-prismos.patch" \
                || [ $? -eq 1 ]   # already applied
        say fetch "sources ready (binutils-$BINUTILS_VER, patched for x86_64-prismos)"
}

# ---- stage: cc ----------------------------------------------------------------
# prism-cc, the driver configure and make will call "the compiler": a
# compile goes through x86_64-prismos-gcc with the do_prog flag set (the
# mlibc sysroot's includes, freestanding, -fPIE -- the same command
# tools/prism.py builds every app with), a link assembles the static-PIE
# sandwich the kernel's loader expects (Scrt1 / crti / crtbeginS / the
# objects / libc.a / crtendS / crtn, -z separate-code -z max-page-size=4096).
# The driver resolves its own paths at run time, so it works unchanged
# behind the bootstrap wrappers (the fast path) or build.sh's real cross
# tools, and it survives the toolchain being rebuilt under it.
do_cc() {
        mkdir -p "$WORK"
        cat > "$WORK/prism-cc" <<'EOF'
#!/bin/sh
# prism-cc -- the compiler driver of phase 4.1 (generated by
# ports/binutils/build.sh): binutils' configure and make talk to it as CC,
# and it answers with PrismOS objects and static PIEs.
#   compile (-c):  x86_64-prismos-gcc, the do_prog discipline of
#                  ports/toolchain turned into driver form
#   preprocess (-E) and the dependency generators (-M...): the same
#                  discipline, no output file
#   link (-o):     the sandwich the kernel's loader expects -- the same
#                  link tools/prism.py makes for every app
set -e
REPO=$(cd "$(dirname "$0")/../.." && pwd)
PREFIX=$REPO/build/toolchain/usr
SYSROOT=$PREFIX/x86_64-prismos
CCRAW=$PREFIX/bin/x86_64-prismos-gcc
LD=$PREFIX/bin/x86_64-prismos-ld
CRTBEGIN=$($CCRAW -print-file-name=crtbeginS.o)
CRTEND=$($CCRAW -print-file-name=crtendS.o)
LIBGCC=$($CCRAW -print-libgcc-file-name)
GCCINC=$($CCRAW -print-file-name=include)
BASE="-O2 -ffreestanding -fPIE -fno-stack-protector -fno-asynchronous-unwind-tables -fno-math-errno"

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
        exec "$CCRAW" $BASE -nostdinc -isystem "$GCCINC" \
                -isystem "$SYSROOT/usr/include" "$@"
}

# ---- the link: the sandwich of tools/prism.py's compile_and_link ----
# configure's probes hand the driver a .c (compile and link in one
# command); make's link rules hand it objects and archives.  Both end in
# the same sandwich.
link() {
        out= objs= archives= libs= ldirs= srcs= tmpobjs= cppflags=
        while [ $# -gt 0 ]; do
                case "$1" in
                -o)         out=$2; shift 2 ;;
                --version|-v|-V|-qversion|-dumpversion|-dumpmachine|-print-*)
                            exec "$CCRAW" "$@" ;;
                # -I / -D / -U belong to the compile half of a one-command
                # compile-and-link (configure's "usable gmp.h at link time"
                # probe includes <gmp.h> through -I../gmp); the rest is
                # dropped as before.
                -I|-D|-U)   cppflags="$cppflags $1$2"; shift 2 ;;
                -I*|-D*|-U*) cppflags="$cppflags $1"; shift ;;
                -g*|-O*|-f*|-W*|-m*|-pedantic*|-std*|-c|-pedantic)
                            shift ;;
                -L)         ldirs="$ldirs $2"; shift 2 ;;
                -L*)        ldirs="$ldirs ${1#-L}"; shift ;;
                -l)         libs="$libs $2"; shift 2 ;;
                -l*)        libs="$libs ${1#-l}"; shift ;;
                *.lo)       objs="$objs ${1%.lo}.o"; shift ;;
                *.o)        objs="$objs $1"; shift ;;
                *.a)        archives="$archives $1"; shift ;;
                *.c)        srcs="$srcs $1"; shift ;;
                *)          shift ;;
                esac
        done
        # a compiler's default output name, the way configure's "whether the
        # C compiler works" probe uses it (no -o in the command)
        [ -n "$out" ] || out=a.out

        # the one-command compile-and-link of configure's probes
        for f in $srcs; do
                o=$(mktemp "$(dirname "$0")/prism-cc.XXXXXX")
                if ! "$CCRAW" $BASE -nostdinc -isystem "$GCCINC" \
                                -isystem "$SYSROOT/usr/include" $cppflags -c "$f" -o "$o"; then
                        rm -f "$o"
                        exit 1
                fi
                objs="$objs $o"
                tmpobjs="$tmpobjs $o"
        done
        [ -n "$objs" ] || { echo "prism-cc: nothing to link" >&2; exit 1; }

        # -lfoo resolves against the -L list (the build's own directories:
        # libz from the in-tree zlib, nothing else should appear)
        resolved=
        for l in $libs; do
                found=
                for d in $ldirs; do
                        if [ -f "$d/lib$l.a" ]; then found="$d/lib$l.a"; break; fi
                done
                # phase 5.2: a native gcc's link lines name system libraries
                # (-lm, -lpthread, -ldl ...) that live inside libc.a on
                # PrismOS (libm and friends are stubs); anything else may
                # still come from the sysroot's own archives.
                if [ -z "$found" ] && [ -f "$SYSROOT/usr/lib/lib$l.a" ]; then
                        case "$l" in
                        c|m|pthread|dl|rt|util|crypt|resolv) found= ;;
                        *) found="$SYSROOT/usr/lib/lib$l.a" ;;
                        esac
                fi
                if [ -z "$found" ]; then
                        case "$l" in
                        c|m|pthread|dl|rt|util|crypt|resolv|gcc|gcc_eh) continue ;;
                        esac
                        echo "prism-cc: cannot resolve -l$l" >&2; exit 1
                fi
                resolved="$resolved $found"
        done

        # libc.a leads the group: the utilities ask the C library for
        # getopt_long (and fnmatch, getcwd, ...) before libiberty.a -- whose
        # getopt.o / fnmatch.o are REQUIRED_OFILES, always in the archive --
        # is ever scanned.  A shared libc never sees the conflict (no member
        # extraction); a static one resolves it by order, the group keeping
        # the archives' mutual dependencies satisfiable in both directions.
        "$LD" -m elf_x86_64 -pie --no-dynamic-linker -z separate-code \
                -z max-page-size=4096 -z noexecstack -z norelro -e _start \
                -o "$out" \
                "$SYSROOT/usr/lib/Scrt1.o" "$SYSROOT/usr/lib/crti.o" \
                "$CRTBEGIN" \
                $objs \
                --start-group $PRISM_CC_PRE_LIBS "$SYSROOT/usr/lib/libc.a" \
                $archives $resolved $PRISM_CC_EXTRA_LIBS "$LIBGCC" --end-group \
                "$CRTEND" "$SYSROOT/usr/lib/crtn.o"
        rc=$?
        rm -f $tmpobjs
        exit $rc
}

case " $* " in
*" -E "*|*" -M"*) compile "$@" ;;
*" -c "*)          compile "$@" ;;
*)                 link "$@" ;;
esac
EOF
        chmod +x "$WORK/prism-cc"
        say cc "$WORK/prism-cc (compile: $PREFIX/bin/x86_64-prismos-gcc, link: the static-PIE sandwich)"
}

# ---- stage: configure ---------------------------------------------------------
# host = target = x86_64-prismos, build = whatever runs this script: a
# plain cross compile of the utilities.  Since phase 5.1 gas and ld are on
# the build list too (`as` and `ld` are the "native binutils": an assembler
# and a linker that run on PrismOS and produce PrismOS code), gdb and
# friends are off the way ports/toolchain/build.sh already does it, and the
# libraries the tools need -- libiberty, bfd, opcodes, libsframe, the
# in-tree zlib -- are archived by the cross AR / RANLIB ("used by the
# builds").  Three flags are the native linker's own:
#   --with-lib-path=/usr/lib:/lib
#       the default library search of the linker that lives *on* the target:
#       the image is usr-merged and the dev image's sysroot is simply "/"
#       (phase 4.5), so `ld -lc` finds /usr/lib/libc.a with no -L; ld.so and
#       friends in /lib resolve through the usr-merge symlink
#   --disable-plugins
#       linker plugins are dlopen'ed (LTO); a static PIE has no dlopen to
#       offer and no plugin to load -- phase 5.2 builds gcc without LTO
#   (no --with-sysroot: paths are absolute on the target, "/" is the sysroot)
do_configure() {
        [ -d "$SRC/binutils-$BINUTILS_VER" ] || do_fetch
        [ -x "$WORK/prism-cc" ] || do_cc
        rm -rf "$WORK/obj"
        mkdir -p "$WORK/obj"
        cd "$WORK/obj"
        say configure "--host=x86_64-prismos --target=x86_64-prismos"
        BUILD=$(sh "$REPO/usr/ports/toolchain/guess.sh" "$SRC/binutils-$BINUTILS_VER/config.guess")
        env CC="$WORK/prism-cc" \
            AR="$PREFIX/bin/x86_64-prismos-ar" \
            RANLIB="$PREFIX/bin/x86_64-prismos-ranlib" \
            STRIP="$PREFIX/bin/x86_64-prismos-strip" \
            CFLAGS="-O2" \
            LDFLAGS="" \
        "$SRC/binutils-$BINUTILS_VER/configure" \
                --build="$BUILD" \
                --host=x86_64-prismos \
                --target=x86_64-prismos \
                --prefix=/usr \
                --disable-nls --disable-werror --disable-shared \
                --disable-gdb --disable-gdbserver --disable-gprofng \
                --disable-gold --disable-libctf --disable-sim \
                --disable-plugins \
                --with-lib-path=/usr/lib:/lib \
                --enable-deterministic-archives \
                > "$WORK/configure.log" 2>&1 \
                || { tail -30 "$WORK/configure.log"; exit 1; }
        say configure "done (log: $WORK/configure.log)"
}

# ---- stage: build --------------------------------------------------------------
# The utilities' subtree plus gas and ld: all-binutils, all-gas and all-ld
# pull the libraries they need (libiberty, bfd, opcodes, libsframe, zlib)
# through the top-level's own dependencies.
do_build() {
        [ -x "$WORK/prism-cc" ] || do_cc
        [ -f "$WORK/obj/Makefile" ] || do_configure
        cd "$WORK/obj"
        say build "make -j$JOBS all-binutils all-gas all-ld (ar, ranlib, nm-new, objdump, strip-new, as-new, ld-new...)"
        make -j"$JOBS" all-binutils all-gas all-ld > "$WORK/build.log" 2>&1 \
                || { tail -40 "$WORK/build.log"; exit 1; }
        for t in ar ranlib $BUILD_NAME_NM $BUILD_NAME_STRIP objdump readelf objcopy; do
                [ -f "binutils/$t" ] || { echo "ports/binutils: binutils/$t missing" >&2; exit 1; }
        done
        for t in $BUILD_NAME_AS $BUILD_NAME_LD; do
                [ -f "$t" ] || { echo "ports/binutils: $t missing" >&2; exit 1; }
        done
        say build "the utilities are PrismOS binaries (binutils/, gas/, ld/ in $WORK/obj)"
}

# built_name tool -- where a tool lives in the build tree, relative to obj/
# (the map of the top of this file, in one place for stage and verify).
built_name() {
        case "$1" in
        nm)    echo "binutils/$BUILD_NAME_NM" ;;
        strip) echo "binutils/$BUILD_NAME_STRIP" ;;
        as)    echo "$BUILD_NAME_AS" ;;
        ld)    echo "$BUILD_NAME_LD" ;;
        *)     echo "binutils/$1" ;;
        esac
}

# ---- stage: stage --------------------------------------------------------------
# All nine, under their image names, stripped with the cross strip into
# build/binutils-out.  The loader streams segments from the file (phase 4.x
# lifted the old 4 MiB whole-file read), so the ceiling is MAX_STAGED, a
# sanity bound, not the loader's.
do_stage() {
        do_build
        mkdir -p "$OUT"
        STRIP=$PREFIX/bin/x86_64-prismos-strip
        for t in $TOOLS; do
                say stage "stripping $t"
                $STRIP --strip-all -o "$OUT/$t" "$WORK/obj/$(built_name "$t")"
                size=$(wc -c < "$OUT/$t")
                [ "$size" -le "$MAX_STAGED" ] || {
                        echo "ports/binutils: $t is $size bytes stripped, over MAX_STAGED ($MAX_STAGED)" >&2
                        exit 1
                }
        done
        do_selfhost
        say stage "$OUT: $(ls "$OUT" | tr '\n' ' ')"
}

# ---- stage: selfhost -----------------------------------------------------------
# Phase 5.1's proof is "run on PrismOS to assemble and link a program", and
# the target has no compiler yet (5.2), so the program's inputs are staged
# here, on the host, where a compiler exists:
#   hello.s        a freestanding assembly program (PrismOS syscalls 1 and 0
#                  straight, no libc): `as` turns it into an object, `ld`
#                  into a static PIE, the kernel runs it
#   hello-libc.o   the same idea through the C library: hello-libc.c compiled
#                  here by the cross gcc with prism-cc's compile discipline;
#                  on the target `ld` links it against /usr/lib/libc.a with
#                  the crt sandwich -- the native twin of prism-cc's link
# Both land in build/binutils-out/selfhost; the Makefile's root rule puts
# the directory at /usr/share/prismos/selfhost in the image.
do_selfhost() {
        [ -x "$WORK/prism-cc" ] || do_cc
        mkdir -p "$OUT/selfhost"
        cp "$SELFHOST/hello.s" "$OUT/selfhost/hello.s"
        say selfhost "hello-libc.c -> hello-libc.o (cross gcc, prism-cc compile flags)"
        "$WORK/prism-cc" -c "$SELFHOST/hello-libc.c" -o "$OUT/selfhost/hello-libc.o"
        say selfhost "$OUT/selfhost: $(ls "$OUT/selfhost" | tr '\n' ' ')"
}

# ---- stage: verify -------------------------------------------------------------
# The loader's own checks on each of the nine (verify.sh's custom mode), on
# the unstripped binary -- the symbols the diet checks live in, exactly the
# way tools/prism.py verifies an app before staging its stripped half.
# The diet each tool actually speaks, traced under prism_emu (-v,
# tests/binutils_test.py drives the same scenarios): write / read / open /
# close / lseek, the stat pair and lstat, mmap (mlibc's allocator) with
# munmap when it frees, fcntl for the close-on-exec mark, ioctl's isatty
# probe, getpid and arch_prctl from the library's own startup, dup / unlink
# for the archive and rename dance of ar / ranlib / strip.  The symbols:
# the bfd call every tool opens its files through, and getopt_long -- the
# GNU long-option entry phase 4.1 added the glibc option to mlibc for.
#
# as and ld (phase 5.1) are held to the common core only -- the calls the
# bfd and libc startup paths every tool shares make (write, read, open,
# close, lseek, stat, fstat, mmap, fcntl, ioctl, arch_prctl, getpid) --
# and to bfd_openw, the call both create their output through (the five
# older tools mostly read).  Their remaining calls (unlink, chmod, ftruncate,
# utimensat...) are the kernel's to serve and the emulated and QEMU runs'
# to prove, not this static pass's to guess.
do_verify() {
        [ -f "$WORK/obj/binutils/ar" ] || do_build
        diet_ar="1 2 13 14 15 16 17 19 20 22 23 27 29 133 36 58"
        diet_ranlib="1 2 13 14 15 16 17 19 20 22 23 27 29 133 36 58"
        diet_nm="1 2 13 14 15 16 19 20 22 27 29 36 58"
        diet_objdump="1 2 13 14 15 16 19 20 22 23 27 29 36"
        diet_strip="1 2 13 14 15 16 19 20 22 27 29 133 36 58"
        diet_as="1 2 13 14 15 16 19 20 22 27 29 36"
        diet_ld="1 2 13 14 15 16 19 20 22 27 29 36"
        diet_readelf="1 2 13 14 15 16 19 20 22 27 29 36"
        diet_objcopy="$diet_strip"
        for t in $TOOLS; do
                eval diet="\$diet_$t"
                syms="bfd_openr getopt_long"
                case "$t" in as|ld) syms="bfd_openw" ;; readelf) syms="getopt_long" ;; esac
                say verify "verify.sh $t (loader contract + syscall diet)"
                PRISM_VERIFY_SYSCALLS="$diet" \
                PRISM_VERIFY_SYMBOLS="$syms" \
                sh "$REPO/usr/ports/toolchain/verify.sh" \
                        "$WORK/obj/$(built_name "$t")" "$SYSROOT" custom
        done
        # the proof's staged object is a PrismOS object like any other: the
        # cross nm must read it (it is what `ld` will be handed on the target)
        if [ -f "$OUT/selfhost/hello-libc.o" ]; then
                "$PREFIX/bin/x86_64-prismos-nm" "$OUT/selfhost/hello-libc.o" | grep -q ' T main$' \
                        && say verify "selfhost/hello-libc.o defines main" \
                        || { echo "ports/binutils: selfhost/hello-libc.o has no main" >&2; exit 1; }
        fi
}

case "$STAGE" in
        all)      do_fetch; do_cc; do_configure; do_build; do_stage; do_verify ;;
        fetch)    do_fetch ;;
        cc)       do_cc ;;
        configure) do_configure ;;
        build)    do_build ;;
        stage)    do_stage ;;
        selfhost) do_selfhost ;;
        verify)   do_verify ;;
        *) echo "unknown stage: $STAGE (try: list)" >&2; exit 2 ;;
esac
