#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# OpenJDK 17 for PrismOS: the whole JDK, HotSpot with its two compilers, AWT and
# Swing on X11.  Not there: sound (no ALSA) and the ZGC collector.
#
# Usage:
#   sh usr/ports/openjdk/build.sh [--jobs n] [stage <name>|list]
#
# On Linux it is compiled with the PrismOS gcc, by a ready-made JDK 17: javac is
# written in Java.  On PrismOS the JDK made on Linux, or the package, does it.
#
# Requirements: the toolchain; the X libraries of the packages in
# build/prkgs-root (`make prkgimage`), or of the system on PrismOS; bash, zip,
# unzip, file and autoconf (tools.sh for PrismOS).
set -e

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
PORT=$REPO/usr/ports/openjdk
SRC=$REPO/build/toolchain-src
WORK=$REPO/build/openjdk
OUT=$WORK/out
HOME17=usr/lib/jvm/openjdk-17
JOBS=$(nproc 2>/dev/null || echo 1)
[ "$JOBS" -gt 8 ] && JOBS=8
VERSION=17.0.21.1
BUILD=2
JDK=OpenJDK17U-jdk-sources_${VERSION}_$BUILD.tar.gz
JDK_SHA=8f1f079f28e006318c4f79f0736dbc1300cb4a07f8b7e3ff4d8efc3ef914ea73
BOOT=OpenJDK17U-jdk_x64_linux_hotspot_${VERSION}_$BUILD.tar.gz
BOOT_SHA=0b0ac5eab6db6abaec68c9913bcddb31321e5da411c45073d520d9c125e6f7b4
CUPS=cups-2.4.11-source.tar.gz
CUPS_SHA=9a88fe1da3a29a917c3fc67ce6eb3178399d68e1a548c6d86c70d9b13651fd71
STAGE=all

while [ $# -gt 0 ]; do
	case "$1" in
	--jobs) JOBS=$2; shift 2 ;;
	stage)  STAGE=$2; shift 2 ;;
	list)   echo "fetch patch configure compile install"; exit 0 ;;
	*) echo "usage: $0 [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
	esac
done

say() { printf '[openjdk/%s] %s\n' "$1" "$2"; }
die() { echo "ports/openjdk: $*" >&2; exit 1; }
if [ "$(uname -s)" = PrismOS ]; then NATIVE=1; else NATIVE=; fi

fetch() { # sha256 archive url
	f=$SRC/$2
	if [ ! -f "$f" ]; then
		say fetch "$2"
		curl -fsSL --retry 3 -o "$f.part" "$3" || die "cannot download $3"
		mv "$f.part" "$f"
	fi
	echo "$1  $f" | sha256sum -c --quiet - || die "$2: wrong sha256, remove it and try again"
}

do_fetch() {
	a=https://github.com/adoptium/temurin17-binaries/releases/download/jdk-$VERSION%2B$BUILD
	mkdir -p "$SRC"
	fetch $JDK_SHA "$JDK" "$a/$JDK"
	fetch $CUPS_SHA "$CUPS" "https://github.com/OpenPrinting/cups/releases/download/v2.4.11/$CUPS"
	[ -n "$NATIVE" ] || fetch $BOOT_SHA "$BOOT" "$a/$BOOT"
	say fetch "sources ready"
}

unpack() { # archive directory [member]
	rm -rf "${WORK:?}/$2"
	mkdir -p "$WORK/$2"
	tar xzf "$SRC/$1" -C "$WORK/$2" --strip-components=1 ${3:+"$3"}
}

do_patch() {
	unpack "$JDK" src
	(cd "$WORK/src" && patch -p1 -s < "$PORT/prismos.patch") || die "prismos.patch does not apply"
	unpack "$CUPS" cups cups-2.4.11/cups	# headers only: the JDK opens the library if there is one
	[ -n "$NATIVE" ] || unpack "$BOOT" boot-jdk
	say patch "ready"
}

do_configure() {
	if [ -n "$NATIVE" ]; then
		x=/usr boot=/$HOME17
		[ -x $boot/bin/javac ] || die "no JDK in $boot: install the package openjdk17"
		set -- --build=x86_64-unknown-linux-musl --host=x86_64-unknown-linux-musl \
			CXXFILT=/usr/bin/cat	# no c++filt here: only for the text of an error
	else
		x=$WORK/x boot=$WORK/boot-jdk t=$REPO/build/toolchain/usr/bin/x86_64-prismos
		[ -f "$REPO/build/prkgs-root/usr/lib/libXtst.so" ] || die "no X libraries in build/prkgs-root: make prkgimage"
		mkdir -p "$x/include"
		for d in X11 fontconfig; do ln -sfn "$REPO/build/prkgs-root/usr/include/$d" "$x/include/$d"; done
		ln -sfn "$REPO/build/prkgs-root/usr/lib" "$x/lib"
		set -- --openjdk-target=x86_64-unknown-linux-musl --with-build-jdk="$boot" BUILD_CC=gcc BUILD_CXX=g++ \
			AR="$t-ar" NM="$t-nm" STRIP="$t-strip" OBJCOPY="$t-objcopy" OBJDUMP="$t-objdump" READELF="$t-readelf"
	fi
	rm -rf "$WORK/build"
	mkdir -p "$WORK/build"
	cd "$WORK/build"
	bash "$WORK/src/configure" "$@" --with-boot-jdk="$boot" CC="$PORT/prism-cc" CXX="$PORT/prism-c++" \
		--x-includes="$x/include" --x-libraries="$x/lib" --with-cups-include="$WORK/cups" \
		--with-fontconfig-include="$x/include" --with-freetype=bundled --with-zlib=bundled \
		--with-libjpeg=bundled --with-giflib=bundled --with-libpng=bundled --with-lcms=bundled \
		--with-harfbuzz=bundled --with-stdc++lib=dynamic --with-jvm-variants=server \
		--with-jvm-features=-zgc --with-debug-level=release --with-native-debug-symbols=none \
		--disable-warnings-as-errors --disable-precompiled-headers \
		--with-version-string=$VERSION+$BUILD --with-vendor-name=PrismOS --with-jobs="$JOBS" \
		> "$WORK/configure.log" 2>&1 || { tail -n 30 "$WORK/configure.log" >&2; die "configure failed"; }
	say configure "ready"
}

do_compile() {
	cd "$WORK/build"
	make images LOG=warn JOBS="$JOBS" > "$WORK/compile.log" 2>&1 \
		|| { grep -E 'error|undefined' "$WORK/compile.log" | head -n 40 >&2; die "make failed (log: $WORK/compile.log)"; }
	say compile "ready"
}

do_install() {
	rm -rf "$OUT"
	mkdir -p "$OUT/usr/lib/jvm" "$OUT/usr/bin"
	cp -a "$WORK/build/images/jdk" "$OUT/$HOME17"
	rm -rf "${OUT:?}/$HOME17/demo" "$OUT/$HOME17/man"
	for b in "$OUT/$HOME17"/bin/*; do
		ln -s "../lib/jvm/openjdk-17/bin/$(basename "$b")" "$OUT/usr/bin/"
	done
	say install "$OUT: $(du -sh "$OUT" | cut -f1)"
}

case $STAGE in
all) do_fetch; do_patch; do_configure; do_compile; do_install ;;
fetch|patch|configure|compile|install) "do_$STAGE" ;;
*) die "no stage $STAGE" ;;
esac
