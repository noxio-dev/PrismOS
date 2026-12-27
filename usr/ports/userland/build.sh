#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# Phase 4.4 -- the userspace built with the PrismOS toolchain: GNU `make`,
# coreutils, diffutils, findutils and pkg-config, cross-built for
# x86_64-prismos as static PIEs and installed into the image.  This is the
# first software the roadmap asks for that exists for no other reason than
# to *build* software: the toolbox phase 5's self-hosting stands on.
#
# Same recipe as the binutils port (phase 4.1): every package is configured
# --host=x86_64-prismos (its config.sub taught the triplet, idempotently),
# compiled and linked through `prism-cc`, the mini driver that does the
# do_prog compile discipline and the static-PIE link sandwich the kernel's
# loader expects, then stripped by the cross strip under the kernel's 4 MiB
# whole-file read (MAX_ELF_FILE).
#
# Packages (versions overridable from the environment):
#   make        4.4.1    /usr/bin/make
#   coreutils   9.5      /usr/bin/coreutils + one symlink per program
#                        (--enable-single-binary=symlinks: one 4 MiB-capped
#                        file instead of 100 of them)
#   diffutils   3.10     /usr/bin/{diff,cmp,diff3,sdiff}
#   findutils   4.10.0   /usr/bin/{find,xargs}
#   patch       2.8      /usr/bin/patch
#   pkg-config  0.29.2   /usr/bin/pkg-config (its bundled glib)
#
# Everything lands in /usr/bin, as on Linux.  BusyBox is still built whole
# but the Makefile's root rule only links an applet where no GNU program
# already owns the name (so `ls`, `cp`, `find`... are the GNU ones; `sh`,
# `login`, `mount`, `ps`... stay BusyBox's).
#
# Usage:
#   sh ports/userland/build.sh               # every stage, every package
#   sh ports/userland/build.sh stage <name>  # one stage (fetch cc build
#                                            #   stage verify)
#   sh ports/userland/build.sh list
#
# Environment / flags:
#   --prefix <dir>    toolchain prefix (default build/toolchain/usr)
#   --src <dir>       sources directory (default build/toolchain-src)
#   --jobs <n>        parallel jobs (default nproc, capped at 8)
#   --only <pkg>      one package (make coreutils diffutils findutils patch
#                     pkg-config) instead of all six
#   GNU_MIRROR        default https://mirrors.kernel.org/gnu
#
# Requirements: whatever `make mlibc` already needed (the toolchain prefix
# with the mlibc sysroot), the host's own cc (coreutils' build-time prime
# table generator), curl and tar.
set -e

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
PREFIX=$REPO/build/toolchain/usr
SYSROOT=$PREFIX/x86_64-prismos
SRC=$REPO/build/toolchain-src
WORK=$REPO/build/userland-native
OUT=$REPO/build/userland-out
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8
GNU_MIRROR=${GNU_MIRROR:-https://mirrors.kernel.org/gnu}
MAKE_VER=${MAKE_VER:-4.4.1}
COREUTILS_VER=${COREUTILS_VER:-9.5}
DIFFUTILS_VER=${DIFFUTILS_VER:-3.10}
FINDUTILS_VER=${FINDUTILS_VER:-4.10.0}
PATCH_VER=${PATCH_VER:-2.8}
PKGCONFIG_VER=${PKGCONFIG_VER:-0.29.2}
PKGS="make coreutils diffutils findutils patch pkg-config"
STAGE=all

while [ $# -gt 0 ]; do
        case "$1" in
        --prefix) PREFIX=$2; SYSROOT=$2/x86_64-prismos; shift 2 ;;
        --src)    SRC=$2; shift 2 ;;
        --jobs)   JOBS=$2; shift 2 ;;
        --only)   PKGS=$2; shift 2 ;;
        stage)    STAGE=$2; shift 2 ;;
        list)     echo "fetch cc build stage verify"; exit 0 ;;
        *) echo "usage: $0 [--prefix dir] [--src dir] [--jobs n] [--only pkg] [stage <name>|list]" >&2; exit 2 ;;
        esac
done

say() { printf '[userland/%s] %s\n' "$1" "$2"; }

# pkg -> tarball file name, upstream URLs (the first that yields a readable
# archive wins), source directory name.
pkg_file() {
        case $1 in
        make)       echo "make-$MAKE_VER.tar.gz" ;;
        coreutils)  echo "coreutils-$COREUTILS_VER.tar.xz" ;;
        diffutils)  echo "diffutils-$DIFFUTILS_VER.tar.xz" ;;
        findutils)  echo "findutils-$FINDUTILS_VER.tar.xz" ;;
        patch)      echo "patch-$PATCH_VER.tar.xz" ;;
        pkg-config) echo "pkg-config-$PKGCONFIG_VER.tar.gz" ;;
        esac
}
pkg_urls() {
        f=$(pkg_file "$1")
        case $1 in
        pkg-config) echo "https://pkgconfig.freedesktop.org/releases/$f" ;;
        *)          echo "$GNU_MIRROR/$1/$f https://ftp.gnu.org/gnu/$1/$f" ;;
        esac
}
pkg_dir() { f=$(pkg_file "$1"); f=${f%.tar.gz}; echo "${f%.tar.xz}"; }

# fetch_tar file url [url ...] -- see ports/binutils/build.sh: --fail so an
# HTTP error page is never saved under the tarball's name, `tar tf` rejects
# anything that is not an archive, a failed attempt drops its .part.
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
        echo "ports/userland: $f: the download failed or is not a tarball" >&2
        exit 1
}

[ -x "$PREFIX/bin/x86_64-prismos-gcc" ] || {
        echo "ports/userland: no toolchain in $PREFIX -- run \`make mlibc\` first" >&2
        exit 1
}
[ -f "$SYSROOT/usr/lib/libc.a" ] || {
        echo "ports/userland: no libc.a in the sysroot -- run \`make mlibc\` first" >&2
        exit 1
}

# ---- stage: fetch -------------------------------------------------------------
# Tarball, extraction, and the one change every package needs: each
# config.sub (and the nested ones pkg-config's bundled glib carries) learns
# the prismos OS word, the way ports/toolchain taught binutils and gcc.
# The sed anchors on `serenity*` -- the entry the toolchain patch also sits
# beside -- and is idempotent (already-taught files are left alone).
teach_triplet() { # dir
        for sub in $(find "$1" -name config.sub); do
                grep -q 'prismos\*' "$sub" && continue
                sed -i 's/| serenity\* /| serenity* | prismos* /' "$sub"
                grep -q 'prismos\*' "$sub" && continue
                # An old config.sub (pkg-config 0.29.2 ships a 2013 one, and
                # its bundled glib another) has no serenity* entry to anchor
                # on: replace it with a recent one an earlier package of this
                # port already got taught -- config.sub is backward compatible.
                good=
                for cand in "$SRC"/make-*/build-aux/config.sub \
                            "$SRC"/coreutils-*/build-aux/config.sub \
                            "$SRC"/diffutils-*/build-aux/config.sub; do
                        [ -f "$cand" ] && grep -q 'prismos\*' "$cand" && { good=$cand; break; }
                done
                [ -n "$good" ] || {
                        echo "ports/userland: $sub: no serenity* anchor and no taught config.sub to copy" >&2
                        exit 1
                }
                cp "$good" "$sub"
        done
}

do_fetch() {
        mkdir -p "$SRC"
        cd "$SRC"
        for p in $PKGS; do
                f=$(pkg_file "$p")
                d=$(pkg_dir "$p")
                if [ ! -f "$f" ]; then
                        say fetch "$f"
                        fetch_tar "$f" $(pkg_urls "$p")
                elif [ ! -d "$d" ] && ! tar tf "$f" >/dev/null 2>&1; then
                        say fetch "$f: not a readable tarball, refetching"
                        rm -f "$f"
                        fetch_tar "$f" $(pkg_urls "$p")
                fi
                if [ ! -d "$d" ]; then
                        say fetch "extracting $f"
                        tar xf "$f"
                fi
                teach_triplet "$SRC/$d"
        done
        say fetch "sources ready ($PKGS), config.sub taught x86_64-prismos"
}

# ---- stage: cc ----------------------------------------------------------------
# prism-cc: the binutils port's driver (a compile is x86_64-prismos-gcc with
# the do_prog flags, a link is the static-PIE sandwich) with the -l rules
# these packages need.  Their configure scripts spell -lm / -lpthread / -lrt
# / -ldl / -lutil / -lc, all of which live inside mlibc's libc.a -- they
# resolve to nothing, instead of the "cannot resolve" error the binutils
# driver (whose only -l is the in-tree zlib) gives.  Anything else resolves
# against the -L list as before.
do_cc() {
        mkdir -p "$WORK"
        cat > "$WORK/prism-cc" <<'EOF'
#!/bin/sh
# prism-cc -- the compiler driver of phase 4.4 (generated by
# ports/userland/build.sh): the packages' configure and make talk to it as
# CC, and it answers with PrismOS objects and static PIEs.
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
        exec "$CCRAW" $BASE -nostdinc -isystem "$GCCINC" \
                -isystem "$SYSROOT/usr/include" "$@"
}

link() {
        out= objs= archives= libs= ldirs= srcs= tmpobjs=
        while [ $# -gt 0 ]; do
                case "$1" in
                -o)         out=$2; shift 2 ;;
                --version|-v|-V|-qversion|-dumpversion|-dumpmachine|-print-*)
                            exec "$CCRAW" "$@" ;;
                -I*|-D*|-U*|-g*|-O*|-f*|-W*|-m*|-pedantic*|-std*|-c|-pedantic)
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
        [ -n "$out" ] || out=a.out

        for f in $srcs; do
                o=$(mktemp "$(dirname "$0")/prism-cc.XXXXXX")
                if ! "$CCRAW" $BASE -nostdinc -isystem "$GCCINC" \
                                -isystem "$SYSROOT/usr/include" -c "$f" -o "$o"; then
                        rm -f "$o"
                        exit 1
                fi
                objs="$objs $o"
                tmpobjs="$tmpobjs $o"
        done
        [ -n "$objs" ] || { echo "prism-cc: nothing to link" >&2; exit 1; }

        resolved=
        for l in $libs; do
                case $l in
                m|c|pthread|rt|dl|util|resolv|crypt) continue ;;  # inside mlibc's libc.a
                esac
                found=
                for d in $ldirs; do
                        if [ -f "$d/lib$l.a" ]; then found="$d/lib$l.a"; break; fi
                done
                [ -n "$found" ] || { echo "prism-cc: cannot resolve -l$l" >&2; exit 1; }
                resolved="$resolved $found"
        done

        # -z muldefs: the packages bring their own gnulib getopt / optind /
        # optarg, and libc.a's unistd member (pulled in for other POSIX
        # functions) defines the same names.  The first definition wins --
        # the package's objects come before libc.a -- as with a shared libc.
        # So do its libraries: make is compiled with the glob.h of its own
        # libgnu.a, and mlibc's glob() answers "no match" with another number
        # ($(wildcard) then named files that do not exist).
        "$LD" -m elf_x86_64 -pie --no-dynamic-linker -z separate-code \
                -z max-page-size=4096 -z noexecstack -z norelro -z muldefs -e _start \
                -o "$out" \
                "$SYSROOT/usr/lib/Scrt1.o" "$SYSROOT/usr/lib/crti.o" \
                "$CRTBEGIN" \
                $objs \
                --start-group $archives $resolved \
                "$SYSROOT/usr/lib/libc.a" "$LIBGCC" --end-group \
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
        say cc "$WORK/prism-cc"
}

# ---- stage: build -------------------------------------------------------------
# One out-of-tree build directory per package.  Every package is configured
# the same way (cross: --build is the machine running this script,
# --host=x86_64-prismos), the environment carrying the cross tools; the
# package's own arguments follow.  Documentation and message catalogs are
# off, and `make` is told to descend into the code directories only
# (-C lib, -C src, ... one by one -- a SUBDIRS=... on the command line
# propagates to the sub-makes and breaks them): the doc/ and man/ trees run the freshly built programs
# (help2man, makeinfo), which cannot run on the machine doing the build.

# config.guess lives in build-aux/ for make, coreutils, diffutils and
# findutils, at the top for pkg-config.
find_guess() { # srcdir
        for g in "$1/build-aux/config.guess" "$1/config.guess"; do
                [ -f "$g" ] && { echo "$g"; return; }
        done
        echo "ports/userland: no config.guess in $1" >&2
        exit 1
}

# On PrismOS itself (usr/ports/toolchain/native.sh) this is a native build:
# configure may run what it compiles.
build_triplet() { # config.guess
        case $(uname -s) in
        PrismOS) echo x86_64-prismos ;;
        *)       sh "$1" ;;
        esac
}

# configure_pkg name srcdir [extra configure args...]
configure_pkg() {
        p=$1; sd=$2; shift 2
        rm -rf "$WORK/$p"
        mkdir -p "$WORK/$p"
        cd "$WORK/$p"
        say build "$p: configure --host=x86_64-prismos"
        BUILD=$(build_triplet "$(find_guess "$sd")")
        # mlibc declares renameat2 but PrismOS has none behind it: each mv would
        # print mlibc's "missing sysdep" before falling back on renameat.
        # gl_cv_func_fflush_stdin: gnulib's fseeko.c only takes a libc it does not
        # know with the answer of a cross build; on PrismOS configure would test.
        # FORCE_UNSAFE_CONFIGURE: on PrismOS the build may well run as root.
        env gl_cv_onwards_func_renameat2=no gl_cv_func_fflush_stdin=cross \
            FORCE_UNSAFE_CONFIGURE=1 \
            CC="$WORK/prism-cc" \
            AR="$PREFIX/bin/x86_64-prismos-ar" \
            RANLIB="$PREFIX/bin/x86_64-prismos-ranlib" \
            STRIP="$PREFIX/bin/x86_64-prismos-strip" \
            CFLAGS="-O2" \
            LDFLAGS="" \
            PKG_CONFIG=false \
            MAKEINFO=: HELP2MAN=: \
        "$sd/configure" \
                --build="$BUILD" \
                --host=x86_64-prismos \
                --prefix=/usr \
                --disable-nls --disable-rpath --disable-dependency-tracking \
                "$@" \
                > "$WORK/$p-configure.log" 2>&1 \
                || { tail -30 "$WORK/$p-configure.log"; exit 1; }
}

# make_pkg name [make args...] -- parallel build, log kept, tail on failure
make_pkg() {
        p=$1; shift
        cd "$WORK/$p"
        say build "$p: make -j$JOBS $*"
        make -j"$JOBS" "$@" MAKEINFO=: HELP2MAN=: > "$WORK/$p-build.log" 2>&1 \
                || { tail -40 "$WORK/$p-build.log"; exit 1; }
}

# built_pkg name dir -- automake's BUILT_SOURCES step for one directory.  A
# named target (make src/foo, make diff) skips it, and with it the generated
# headers (version.h, gnulib's wrappers) the sources include; the step is a
# fragment whose one rule depends on $(BUILT_SOURCES).
built_pkg() { # name dir
        d=$WORK/$1/$2
        printf 'prism-built: $(BUILT_SOURCES)\n' > "$d/prism-built.mk"
        say build "$1/$2: BUILT_SOURCES"
        ( cd "$d" \
          && make -j"$JOBS" -f Makefile -f prism-built.mk prism-built MAKEINFO=: HELP2MAN=: \
                > "$WORK/$1-$(echo "$2" | tr / -)-built.log" 2>&1 ) \
                || { tail -30 "$WORK/$1-$(echo "$2" | tr / -)-built.log"; exit 1; }
}

build_make() {
        configure_pkg make "$SRC/make-$MAKE_VER" --without-guile --disable-load
        make_pkg make
        [ -f "$WORK/make/make" ] || { echo "ports/userland: make/make missing" >&2; exit 1; }
}

build_coreutils() {
        sd=$SRC/coreutils-$COREUTILS_VER
        # The one build-time program coreutils runs: make-prime-list writes
        # src/primes.h for `factor`.  It is compiled with the compiler named
        # CC -- ours, which makes a PrismOS binary the host cannot run -- so
        # the table is generated here with the host's own cc, once, and the
        # file's timestamp keeps make from regenerating it.
        if [ ! -s "$sd/src/primes.h" ]; then
                say build "coreutils: src/primes.h from the host cc (make-prime-list)"
                mkdir -p "$WORK/hostgen"
                cc -O1 -o "$WORK/hostgen/make-prime-list" "$sd/src/make-prime-list.c"
                "$WORK/hostgen/make-prime-list" 5000 > "$sd/src/primes.h"
        fi
        touch "$sd/src/primes.h"
        # stdbuf needs a preloadable libstdbuf.so and chroot / SELinux / ACL /
        # xattr / capability code the kernel has nothing under; one binary
        # holds the rest, dispatching on argv[0].
        configure_pkg coreutils "$sd" \
                --enable-single-binary=symlinks \
                --enable-no-install-program=stdbuf \
                --disable-acl --disable-xattr --disable-libcap \
                --without-selinux --without-gmp --without-openssl \
                --without-libsmack
        # coreutils 9.5 is a non-recursive automake project: one Makefile at
        # the top, no lib/Makefile or src/Makefile, so build the target by path.
        # A bare target skips automake's BUILT_SOURCES step, and with it the
        # gnulib wrapper headers (lib/wchar.h, lib/uchar.h, lib/stdio.h...) the
        # sources expect first on the include path -- generate them explicitly.
        printf 'prism-built: $(BUILT_SOURCES)\n' > "$WORK/coreutils/prism-built.mk"
        say build "coreutils: BUILT_SOURCES (gnulib wrapper headers)"
        ( cd "$WORK/coreutils" \
          && make -j"$JOBS" -f Makefile -f prism-built.mk prism-built MAKEINFO=: HELP2MAN=: \
                > "$WORK/coreutils-built.log" 2>&1 ) \
                || { tail -30 "$WORK/coreutils-built.log"; exit 1; }
        [ -f "$WORK/coreutils/lib/wchar.h" ] \
                || { echo "ports/userland: lib/wchar.h not generated" >&2; exit 1; }
        make_pkg coreutils src/coreutils
        [ -f "$WORK/coreutils/src/coreutils" ] \
                || { echo "ports/userland: coreutils/src/coreutils missing" >&2; exit 1; }
        # The program names the symlinks will carry: the install target of
        # src/ alone, into a scratch DESTDIR (symlink creation only, nothing
        # of the target runs), read back.
        rm -rf "$WORK/coreutils-inst"
        ( cd "$WORK/coreutils" \
          && make install-exec DESTDIR="$WORK/coreutils-inst" MAKEINFO=: HELP2MAN=: \
                > "$WORK/coreutils-install.log" 2>&1 ) \
                || { tail -30 "$WORK/coreutils-install.log"; exit 1; }
        ls "$WORK/coreutils-inst/usr/bin" | grep -vx coreutils | sort \
                > "$WORK/coreutils.list"
        [ -s "$WORK/coreutils.list" ] \
                || { echo "ports/userland: no coreutils program names found" >&2; exit 1; }
        say build "coreutils: $(wc -l < "$WORK/coreutils.list") programs behind the one binary"
}

build_diffutils() {
        configure_pkg diffutils "$SRC/diffutils-$DIFFUTILS_VER"
        make_pkg diffutils -C lib
        built_pkg diffutils src
        make_pkg diffutils -C src diff cmp diff3 sdiff
        for t in diff cmp diff3 sdiff; do
                [ -f "$WORK/diffutils/src/$t" ] \
                        || { echo "ports/userland: diffutils/src/$t missing" >&2; exit 1; }
        done
}

build_findutils() {
        configure_pkg findutils "$SRC/findutils-$FINDUTILS_VER" --without-selinux
        make_pkg findutils -C gl/lib
        make_pkg findutils -C lib
        built_pkg findutils find
        make_pkg findutils -C find find
        built_pkg findutils xargs
        make_pkg findutils -C xargs xargs
        for t in find/find xargs/xargs; do
                [ -f "$WORK/findutils/$t" ] \
                        || { echo "ports/userland: findutils/$t missing" >&2; exit 1; }
        done
}

build_patch() {
        configure_pkg patch "$SRC/patch-$PATCH_VER" --disable-xattr
        make_pkg patch -C lib
        built_pkg patch src
        make_pkg patch -C src patch
        [ -f "$WORK/patch/src/patch" ] || { echo "ports/userland: patch/src/patch missing" >&2; exit 1; }
}

# iconv_stub -- mlibc has no iconv (no <iconv.h>, no iconv_open), and glib
# (pkg-config's bundled copy) refuses to configure without one.  pkg-config
# only handles ASCII / UTF-8 text, so a stub that always reports "no such
# conversion" is enough: iconv_open fails with EINVAL, glib falls back to
# its own UTF-8 paths.  Header + libiconv.a in $WORK/iconv, found through
# -I / -L / -liconv.
iconv_stub() {
        mkdir -p "$WORK/iconv/include" "$WORK/iconv/lib"
        cat > "$WORK/iconv/include/iconv.h" <<'EOT'
#ifndef _PRISM_ICONV_H
#define _PRISM_ICONV_H
#include <stddef.h>
typedef void *iconv_t;
#ifdef __cplusplus
extern "C" {
#endif
iconv_t iconv_open(const char *to, const char *from);
size_t iconv(iconv_t cd, char **in, size_t *inleft, char **out, size_t *outleft);
int iconv_close(iconv_t cd);
#ifdef __cplusplus
}
#endif
#endif
EOT
        cat > "$WORK/iconv/iconv.c" <<'EOT'
#include <errno.h>
#include <iconv.h>
iconv_t iconv_open(const char *to, const char *from)
{ (void)to; (void)from; errno = EINVAL; return (iconv_t)-1; }
size_t iconv(iconv_t cd, char **in, size_t *il, char **out, size_t *ol)
{ (void)cd; (void)in; (void)il; (void)out; (void)ol; errno = EBADF; return (size_t)-1; }
int iconv_close(iconv_t cd)
{ (void)cd; return 0; }
EOT
        "$WORK/prism-cc" -O2 -I"$WORK/iconv/include" -c "$WORK/iconv/iconv.c" \
                -o "$WORK/iconv/iconv.o" \
                || { echo "ports/userland: the iconv stub did not compile" >&2; exit 1; }
        rm -f "$WORK/iconv/lib/libiconv.a"
        "$PREFIX/bin/x86_64-prismos-ar" rcs "$WORK/iconv/lib/libiconv.a" "$WORK/iconv/iconv.o"
}

# pkg-config 0.29.2 carries its own glib (--with-internal-glib), which
# configures as a nested package: the answers it would get by running test
# programs are given on the environment (the stack grows down, no leading
# underscore on symbols, the re-entrant getpwuid_r / getgrgid_r exist), and
# this old code base needs gcc 14's newer defaults turned down (implicit
# declarations, pointer conversions) to compile.  memalign / valloc exist
# in mlibc as panicking stubs ("Not implemented"): glib is told they are
# absent so its slice allocator takes posix_memalign instead.
build_pkgconfig() {
        glib_cache="glib_cv_stack_grows=no glib_cv_uscore=no \
ac_cv_func_posix_getpwuid_r=yes ac_cv_func_posix_getgrgid_r=yes \
ac_cv_func_memalign=no ac_cv_func_valloc=no ac_cv_func_pvalloc=no"
        sd=$SRC/pkg-config-$PKGCONFIG_VER
        iconv_stub
        rm -rf "$WORK/pkg-config"
        mkdir -p "$WORK/pkg-config"
        cd "$WORK/pkg-config"
        say build "pkg-config: configure --host=x86_64-prismos --with-internal-glib"
        BUILD=$(build_triplet "$(find_guess "$sd")")
        env $glib_cache \
            CC="$WORK/prism-cc" \
            AR="$PREFIX/bin/x86_64-prismos-ar" \
            RANLIB="$PREFIX/bin/x86_64-prismos-ranlib" \
            STRIP="$PREFIX/bin/x86_64-prismos-strip" \
            CFLAGS="-O2 -std=gnu99 -Wno-implicit-function-declaration -Wno-int-conversion -Wno-incompatible-pointer-types -I$WORK/iconv/include" \
            LDFLAGS="-L$WORK/iconv/lib" \
            LIBS="-liconv" \
        "$sd/configure" \
                --build="$BUILD" \
                --host=x86_64-prismos \
                --prefix=/usr \
                --with-internal-glib --disable-host-tool \
                --with-pc-path=/usr/lib/pkgconfig:/usr/share/pkgconfig \
                > "$WORK/pkg-config-configure.log" 2>&1 \
                || { tail -30 "$WORK/pkg-config-configure.log"; exit 1; }
        say build "pkg-config: make -j$JOBS"
        make -j"$JOBS" > "$WORK/pkg-config-build.log" 2>&1 \
                || { tail -40 "$WORK/pkg-config-build.log"; exit 1; }
        [ -f "$WORK/pkg-config/pkg-config" ] \
                || { echo "ports/userland: pkg-config/pkg-config missing" >&2; exit 1; }
}

do_build() {
        [ -d "$SRC/$(pkg_dir "$(echo $PKGS | cut -d' ' -f1)")" ] || do_fetch
        do_cc   # always regenerated: the driver is part of this script
        for p in $PKGS; do
                case $p in
                make)       build_make ;;
                coreutils)  build_coreutils ;;
                diffutils)  build_diffutils ;;
                findutils)  build_findutils ;;
                patch)      build_patch ;;
                pkg-config) build_pkgconfig ;;
                esac
        done
        say build "done: $PKGS"
}

# ---- stage: stage -------------------------------------------------------------
# Layout of build/userland-out, mirrored by the Makefile's root rule:
#   make pkg-config            -> /usr/bin
#   gnu/<name>                 -> /usr/bin   (coreutils, diff, find, ...)
#   coreutils.list             the names to symlink to `coreutils`
# Every file stripped with the cross strip (the kernel reads whole files:
# 4 MiB cap, checked here so a too-big binary fails the build, not the boot).
strip_to() { # unstripped dest
        "$PREFIX/bin/x86_64-prismos-strip" --strip-all -o "$2" "$1"
        sz=$(wc -c < "$2")
        [ "$sz" -le 4194304 ] || {
                echo "ports/userland: $2 is $sz bytes, over the loader's 4 MiB cap" >&2
                exit 1
        }
}

do_stage() {
        do_build
        mkdir -p "$OUT/gnu"
        for p in $PKGS; do
                say stage "$p"
                case $p in
                make)       strip_to "$WORK/make/make" "$OUT/make" ;;
                pkg-config) strip_to "$WORK/pkg-config/pkg-config" "$OUT/pkg-config" ;;
                coreutils)  strip_to "$WORK/coreutils/src/coreutils" "$OUT/gnu/coreutils"
                            cp "$WORK/coreutils.list" "$OUT/coreutils.list" ;;
                diffutils)  for t in diff cmp diff3 sdiff; do
                                    strip_to "$WORK/diffutils/src/$t" "$OUT/gnu/$t"
                            done ;;
                findutils)  strip_to "$WORK/findutils/find/find" "$OUT/gnu/find"
                            strip_to "$WORK/findutils/xargs/xargs" "$OUT/gnu/xargs" ;;
                patch)      strip_to "$WORK/patch/src/patch" "$OUT/gnu/patch" ;;
                esac
        done
        say stage "$OUT: $(ls "$OUT" "$OUT/gnu" | tr '\n' ' ')"
}

# ---- stage: verify ------------------------------------------------------------
# The loader's own checks (verify.sh's custom mode: ET_DYN static PIE, page
# aligned segments, no PT_INTERP / DT_NEEDED / DT_JMPREL, RELATIVE relocs)
# on each unstripped binary, plus the libc entry points every one of them
# is built on.  The per-program syscall diet is NOT declared yet: it is
# read off a prism_emu trace of a real run (the way binutils' lists were),
# which needs the built binaries -- left for the first build to fill in
# (PRISM_VERIFY_SYSCALLS="" skips the diet).
verify_one() { # file
        PRISM_VERIFY_SYSCALLS="" \
        PRISM_VERIFY_SYMBOLS="write read open close" \
        sh "$REPO/usr/ports/toolchain/verify.sh" "$1" "$SYSROOT" custom
}

do_verify() {
        [ -d "$OUT" ] || do_stage
        for p in $PKGS; do
                case $p in
                make)       say verify make;       verify_one "$WORK/make/make" ;;
                pkg-config) say verify pkg-config; verify_one "$WORK/pkg-config/pkg-config" ;;
                coreutils)  say verify coreutils;  verify_one "$WORK/coreutils/src/coreutils" ;;
                diffutils)  for t in diff cmp diff3 sdiff; do
                                    say verify "$t"; verify_one "$WORK/diffutils/src/$t"
                            done ;;
                findutils)  say verify find;  verify_one "$WORK/findutils/find/find"
                            say verify xargs; verify_one "$WORK/findutils/xargs/xargs" ;;
                patch)      say verify patch; verify_one "$WORK/patch/src/patch" ;;
                esac
        done
}

case "$STAGE" in
        all)    do_fetch; do_cc; do_build; do_stage; do_verify ;;
        fetch)  do_fetch ;;
        cc)     do_cc ;;
        build)  do_build ;;
        stage)  do_stage ;;
        verify) do_verify ;;
        *) echo "unknown stage: $STAGE (try: list)" >&2; exit 2 ;;
esac