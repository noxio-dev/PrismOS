#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# What OpenJDK's configure asks for and PrismOS lacks: autoconf, zip and file.
# Into build/jdktools-out, on Linux (cross) or on PrismOS.
#
#   sh usr/ports/openjdk/tools.sh [--jobs n]
#
# Requirements: the toolchain; m4 and perl.
set -e
REPO=$(cd "$(dirname "$0")/../../.." && pwd)
SRC=$REPO/build/toolchain-src
WORK=$REPO/build/jdktools
OUT=$REPO/build/jdktools-out
JOBS=1
[ "$1" = --jobs ] && JOBS=$2
CC=$REPO/usr/ports/openjdk/tool-cc
if [ "$(uname -s)" = PrismOS ]; then
	HERE=--build=x86_64-linux-musl HOST=	# their config.guess does not know PrismOS
else
	HERE= HOST=--host=x86_64-linux-musl
fi

fetch() { # sha256 archive url
	[ -f "$SRC/$2" ] || { curl -fsSL --retry 3 -o "$SRC/$2.part" "$3" && mv "$SRC/$2.part" "$SRC/$2"; }
	echo "$1  $SRC/$2" | sha256sum -c --quiet -
	tar xf "$SRC/$2" -C "$WORK"
}
run() { # log command...
	l=$WORK/$1.log; shift
	"$@" > "$l" 2>&1 || { tail -n 40 "$l" >&2; echo "ports/openjdk/tools: failed (log: $l)" >&2; exit 1; }
}

rm -rf "$WORK" "$OUT"
mkdir -p "$WORK" "$OUT/usr/bin"
fetch ba885c1319578d6c94d46e9b0dceb4014caafe2490e437a0dbca3f270a223f5a autoconf-2.72.tar.xz https://ftp.gnu.org/gnu/autoconf/autoconf-2.72.tar.xz
fetch c9cc77c7c560c543135edc555af609d5619dbef011997e988ce40a3d75d86088 file-5.46.tar.gz https://astron.com/pub/file/file-5.46.tar.gz
fetch f0e8bb1f9b7eb0b01285495a2699df3a4b766784c1765a8f1aeedf63c0806369 zip30.tar.gz https://downloads.sourceforge.net/infozip/zip30.tar.gz

# scripts: the same everywhere, but for the paths of perl and m4
cd "$WORK/autoconf-2.72"
run autoconf-configure ./configure $HERE --prefix=/usr PERL=/usr/bin/perl M4="$(command -v m4)" EMACS=no
run autoconf-make make
run autoconf-install make install DESTDIR="$OUT"
m4=$(command -v m4)
[ "$m4" = /usr/bin/m4 ] || grep -rlF "$m4" "$OUT/usr" | xargs -r sed -i "s|$m4|/usr/bin/m4|g"

# file compiles its magic with itself: a first one for here
cd "$WORK/file-5.46"
# a byte that is no character: the C library refuses the expression
sed -i 's/\\x8a\]{79}/]{79}/' magic/Magdir/apple
o="--prefix=/usr --disable-shared --enable-static --disable-zlib --disable-bzlib --disable-xzlib --disable-zstdlib --disable-lzlib --disable-lrziplib --disable-libseccomp"
if [ -n "$HOST" ]; then
	mkdir here && cd here
	run file-here ../configure $o
	run file-here-make make -j"$JOBS"
	PATH=$PWD/src:$PATH
	cd ..
fi
mkdir target && cd target
run file-configure ../configure $o $HERE $HOST CC="$CC"
run file-make make -j"$JOBS"
run file-install make install DESTDIR="$OUT"

cd "$WORK/zip30"
# its own probes run old C; the answers are those of any system of today
run zip-make make -f unix/Makefile zip CC="$CC" CFLAGS="-O2 -std=gnu89 -I. -DUNIX -DLARGE_FILE_SUPPORT -DUNICODE_SUPPORT -DHAVE_DIRENT_H -DHAVE_TERMIOS_H -DNO_BZIP2_SUPPORT -DNO_ASM -DUIDGID_NOT_16BIT" LFLAGS1= LFLAGS2=
cp zip "$OUT/usr/bin/"

rm -rf "$OUT/usr/share/info" "$OUT/usr/share/man" "$OUT/usr/include" "$OUT"/usr/lib/*.a "$OUT"/usr/lib/*.la "$OUT/usr/lib/pkgconfig"
rmdir "$OUT/usr/lib" 2>/dev/null || :
echo "[openjdk/tools] ready in $OUT"
