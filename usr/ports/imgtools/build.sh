#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# The file system tools tools/mkimage.py runs, for PrismOS to make its own
# disk image: mke2fs and debugfs (e2fsprogs, with e2fsck, tune2fs and dumpe2fs),
# mkfs.fat and fsck.fat (dosfstools), mcopy and the like (mtools).  Dynamic
# programs on the shared libc; they go into the dev image (devroot.sh).
#
# Usage:
#   sh usr/ports/imgtools/build.sh [--jobs n] [stage <name>|list]
#
# Requirements: `make mlibc`; curl, tar, sha256sum and a host cc.
set -e

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
export PRISM_PREFIX="$REPO/build/toolchain/usr"
SRC=$REPO/build/toolchain-src
WORK=$REPO/build/imgtools-native
OUT=$REPO/build/imgtools-out
CC="sh $REPO/usr/ports/git/cc"
T=$PRISM_PREFIX/bin/x86_64-prismos
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8
E2FS=e2fsprogs-1.47.4
MTOOLS=mtools-4.0.50
DOSFS=dosfstools-4.2
HOST=x86_64-linux
STAGE=all

while [ $# -gt 0 ]; do
        case "$1" in
        --jobs) JOBS=$2; shift 2 ;;
        stage)  STAGE=$2; shift 2 ;;
        list)   echo "fetch e2fs mtools dosfs stage verify"; exit 0 ;;
        *) echo "usage: $0 [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
        esac
done

say() { printf '[imgtools/%s] %s\n' "$1" "$2"; }
die() { echo "usr/ports/imgtools: $1" >&2; exit 1; }

[ -x "$T-gcc" ] || die "no toolchain -- run \`make mlibc\` first"

fetch() { # file url sha256
        if [ ! -f "$SRC/$1" ] || [ "$(sha256sum "$SRC/$1" | cut -d' ' -f1)" != "$3" ]; then
                say fetch "$1"
                curl -sS -fL --retry 3 -o "$SRC/$1.part" "$2" || { rm -f "$SRC/$1.part"; die "$1: the download failed"; }
                [ "$(sha256sum "$SRC/$1.part" | cut -d' ' -f1)" = "$3" ] || { rm -f "$SRC/$1.part"; die "$1: its SHA-256 is not $3"; }
                mv "$SRC/$1.part" "$SRC/$1"
        fi
        d=${1%.tar.*}
        [ -d "$SRC/$d" ] || tar xf "$SRC/$1" -C "$SRC"
}

do_fetch() {
        mkdir -p "$SRC"
        fetch $E2FS.tar.xz https://mirrors.edge.kernel.org/pub/linux/kernel/people/tytso/e2fsprogs/v${E2FS#*-}/$E2FS.tar.xz \
                fd5bf388cbdbe006a3d3b318d983b2948382440acc85a87f1e7d108653e8db0b
        fetch $MTOOLS.tar.bz2 https://ftp.gnu.org/gnu/mtools/$MTOOLS.tar.bz2 \
                f3a58e6cfc2634b03c240442548e3b00103692357afc28e1e7104744dd6478b5
        fetch $DOSFS.tar.gz https://github.com/dosfstools/dosfstools/releases/download/v${DOSFS#*-}/$DOSFS.tar.gz \
                64926eebf90092dca21b14259a5301b7b98e7b1943e8a201c7d726084809b527
}

build() { # name srcdir "make targets" configure-args...
        b=$WORK/$1; src=$SRC/$2; targets=$3; name=$1; shift 3
        rm -rf "$b"; mkdir -p "$b"
        # mtools only builds in its own tree
        [ "$name" != mtools ] || { cp -a "$src/." "$b/"; src=.; }
        say "$name" "configure, make -j$JOBS"
        (cd "$b" && CC="$CC" CFLAGS="-O2" AR="$T-ar" RANLIB="$T-ranlib" STRIP="$T-strip" PKG_CONFIG=false \
                sh "$src/configure" --host=$HOST --prefix=/usr --sbindir=/usr/bin --sysconfdir=/etc "$@" \
                > configure.log 2>&1) || { tail -30 "$b/configure.log"; die "$name: configure"; }
        # shellcheck disable=SC2086
        make -C "$b" -j"$JOBS" $targets > "$b/make.log" 2>&1 \
                || { grep -E 'error|undefined|\*\*\*' "$b/make.log" | head -30; die "$name: make"; }
}

do_e2fs() {
        # mlibc's fallocate does nothing and says it worked, and it has no
        # extended attributes.  Not `progs`: e4crypt wants Linux's key ring.
        build e2fs $E2FS libs BUILD_CC=cc \
                --disable-nls --disable-uuidd --disable-fuse2fs --disable-defrag --disable-e2initrd-helper \
                ac_cv_func_fallocate=no ac_cv_func_fallocate64=no \
                ac_cv_func_llistxattr=no ac_cv_header_sys_xattr_h=no \
                --disable-tdb --disable-e2scrub --without-libarchive --without-udev-rules-dir \
                --without-crond-dir --without-systemd-unit-dir
        for p in misc:mke2fs misc:tune2fs misc:dumpe2fs misc:mke2fs.conf e2fsck:e2fsck debugfs:debugfs; do
                make -C "$WORK/e2fs/${p%:*}" -j"$JOBS" "${p#*:}" >> "$WORK/e2fs/make.log" 2>&1 \
                        || { grep -E 'error|undefined|\*\*\*' "$WORK/e2fs/make.log" | head -30; die "e2fs: ${p#*:}"; }
        done
}
# mtools would look for Linux's floppy drives
do_mtools() { HOST=x86_64-unknown-elf build mtools $MTOOLS mtools --without-x --disable-floppyd; }
do_dosfs()  { build dosfs $DOSFS all --without-udev --without-iconv; }

do_stage() {
        rm -rf "$OUT"; mkdir -p "$OUT/usr/bin" "$OUT/etc"
        for f in e2fs/misc/mke2fs e2fs/misc/tune2fs e2fs/misc/dumpe2fs e2fs/e2fsck/e2fsck \
                 e2fs/debugfs/debugfs mtools/mtools dosfs/src/mkfs.fat dosfs/src/fsck.fat; do
                "$T-strip" --strip-all -o "$OUT/usr/bin/${f##*/}" "$WORK/$f"
                chmod 755 "$OUT/usr/bin/${f##*/}"
        done
        for l in mkfs.ext2 mkfs.ext3 mkfs.ext4; do ln -s mke2fs "$OUT/usr/bin/$l"; done
        for l in fsck.ext2 fsck.ext3 fsck.ext4; do ln -s e2fsck "$OUT/usr/bin/$l"; done
        ln -s mkfs.fat "$OUT/usr/bin/mkfs.vfat"
        for l in mcopy mmd mdir mdel mtype mformat minfo mattrib mren mmove mrd mlabel mdeltree; do
                ln -s mtools "$OUT/usr/bin/$l"
        done
        cp "$WORK/e2fs/misc/mke2fs.conf" "$OUT/etc/mke2fs.conf"
        say stage "$OUT"
}

do_verify() {
        for f in mke2fs tune2fs dumpe2fs e2fsck debugfs mtools mkfs.fat fsck.fat; do
                need=$("$T-readelf" -d "$OUT/usr/bin/$f" | sed -n 's/.*NEEDED.*\[\(.*\)\]/\1/p' | tr '\n' ' ')
                [ "${need#libpthread.so }" = "libc.so " ] || die "$f needs: $need"
        done
        say verify "ok, $(du -sh "$OUT" | cut -f1)"
}

case "$STAGE" in
        all)    do_fetch; do_e2fs; do_mtools; do_dosfs; do_stage; do_verify ;;
        fetch|e2fs|mtools|dosfs|stage|verify) "do_$STAGE" ;;
        *) echo "unknown stage: $STAGE (try: list)" >&2; exit 2 ;;
esac
