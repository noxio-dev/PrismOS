#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# The git port: git for x86_64-prismos, with HTTPS.  It needs no library but
# the libc: zlib, the libcurl of usr/ports/curl and the libssl of
# usr/ports/openssl are linked in.  git@host:
# addresses go through the ssh of usr/ports/openssh.
#
# Usage:
#   sh usr/ports/git/build.sh                 # every stage
#   sh usr/ports/git/build.sh stage <name>    # one stage
#   sh usr/ports/git/build.sh list
#
# Requirements: `make mlibc`, `make curl`, and curl, tar (xz) and sha256sum on
# the host.
set -e

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
PORT=$REPO/usr/ports/git
PREFIX=$REPO/build/toolchain/usr
SRC=$REPO/build/toolchain-src
WORK=$REPO/build/git-native
OUT=$REPO/build/git-out/root
SSL=$REPO/build/openssl-out/sysroot/usr
CURL=$REPO/build/curl-native
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8
STAGE=all
STAGES="fetch zlib build stage verify"

GIT=git-2.98.0
GIT_SHA256=e47d8a27b093a7f1c3bb7dd0b11af9a9f187b14b62349033f45e7e3c7ad15725
ZLIB=zlib-1.3.1
ZLIB_SHA256=9a93b2b7dfdac77ceba5a558a580e74667dd6fede4585b91eefb60f03b72df23

while [ $# -gt 0 ]; do
	case "$1" in
	--jobs) JOBS=$2; shift 2 ;;
	stage)  STAGE=$2; shift 2 ;;
	list)   echo "$STAGES"; exit 0 ;;
	*) echo "usage: $0 [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
	esac
done

say() { printf '[git/%s] %s\n' "$1" "$2"; }
die() { echo "usr/ports/git: $*" >&2; exit 1; }

[ -f "$PREFIX/x86_64-prismos/usr/lib/libc.a" ] || die "no libc.a in the sysroot -- run \`make mlibc\` first"
export PRISM_PREFIX=$PREFIX
T=$PREFIX/bin/x86_64-prismos

# ---- stage: fetch -------------------------------------------------------------
fetch() { # sha256 archive url
	f=$SRC/$2
	if [ ! -f "$f" ]; then
		say fetch "$2"
		curl -sS -fL --retry 3 -o "$f.part" "$3" || die "cannot download $3"
		mv "$f.part" "$f"
	fi
	echo "$1  $f" | sha256sum -c --quiet - || die "$2: wrong sha256, remove it and try again"
	[ -d "$SRC/${2%.tar.*}" ] || tar xf "$f" -C "$SRC"
}

do_fetch() {
	mkdir -p "$SRC"
	fetch $GIT_SHA256 $GIT.tar.xz https://mirrors.edge.kernel.org/pub/software/scm/git/$GIT.tar.xz
	fetch $ZLIB_SHA256 $ZLIB.tar.gz https://github.com/madler/zlib/releases/download/v${ZLIB#*-}/$ZLIB.tar.gz
}

# ---- stage: zlib --------------------------------------------------------------
do_zlib() {
	say zlib "$ZLIB (static)"
	rm -rf "$WORK/zlib"
	mkdir -p "$WORK/zlib"
	cp -a "$SRC/$ZLIB/." "$WORK/zlib/"
	cd "$WORK/zlib"
	{ CC=$PORT/cc AR=$T-ar RANLIB=$T-ranlib CFLAGS=-O2 ./configure --static --prefix=/usr &&
		make -j"$JOBS" libz.a; } > "$WORK/zlib.log" 2>&1 || { tail -30 "$WORK/zlib.log"; exit 1; }
}

# ---- stage: build -------------------------------------------------------------
# uname_S is the host's for git's Makefile: named here, it takes no other
# system's settings, and what PrismOS has is listed below.
#
# NO_MMAP: the kernel's mmap copies what it maps, so git reads its packs in
# 1 MiB windows instead of mapping 1 GiB.
#
# NO_PRECOMPILED_HEADER: PrismOS's gcc cannot read one back.
gitmake() {
	make -C "$WORK/src" -j"$JOBS" \
		uname_S=PrismOS uname_M=x86_64 uname_O=PrismOS uname_R=1 uname_P=x86_64 uname_V=1 \
		prefix=/usr sysconfdir=/etc gitexecdir=/usr/libexec/git-core \
		CC="$PORT/cc" AR="$T-ar" STRIP="$T-strip" \
		CFLAGS="-O2 -ffunction-sections -fdata-sections -I$WORK/zlib -I$SSL/include -I$SRC/$CURLSRC/include" \
		CURL_CFLAGS= CURL_LDFLAGS="$CURL/build/lib/.libs/libcurl.a $SSL/lib/libssl.a $SSL/lib/libcrypto.a" \
		CURL_CONFIG=false EXTLIBS="$WORK/zlib/libz.a" \
		SHELL_PATH=/bin/sh DEFAULT_PAGER=less DEFAULT_EDITOR=nano \
		NO_RUST=1 NO_PERL=1 NO_PYTHON=1 NO_TCLTK=1 NO_GETTEXT=1 NO_ICONV=1 \
		NO_EXPAT=1 NO_OPENSSL=1 NO_MMAP=1 NO_REGEX=NeedsStartEnd \
		NO_PRECOMPILED_HEADER=1 \
		HAVE_DEV_TTY=1 HAVE_CLOCK_GETTIME=1 HAVE_CLOCK_MONOTONIC=1 HAVE_GETDELIM=1 \
		INSTALL_SYMLINKS=1 SKIP_DASHED_BUILT_INS=1 NO_INSTALL_HARDLINKS=1 \
		"$@"
}

do_build() {
	[ -f "$CURL/build/lib/.libs/libcurl.a" ] || die "no libcurl.a -- run \`make curl\` first"
	[ -f "$WORK/zlib/libz.a" ] || { do_fetch; do_zlib; }
	rm -rf "$WORK/src"
	cp -a "$SRC/$GIT" "$WORK/src"
	say build "$GIT"
	gitmake all > "$WORK/build.log" 2>&1 || { grep -E 'error|undefined|\*\*\*' "$WORK/build.log" | head -40; tail -5 "$WORK/build.log"; exit 1; }
}

# ---- stage: stage -------------------------------------------------------------
do_stage() {
	rm -rf "$OUT"
	mkdir -p "$OUT"
	gitmake DESTDIR="$OUT" install > "$WORK/install.log" 2>&1 || { tail -30 "$WORK/install.log"; exit 1; }
	# Serving over HTTP, mail and very large repositories: not here.
	c=$OUT/usr/libexec/git-core
	rm -f "$OUT/usr/bin/scalar" "$c/scalar" "$c/git-http-backend" "$c/git-imap-send"
	find "$OUT/usr/bin" "$c" -type f | while read -r f; do
		if head -c4 "$f" | grep -q ELF; then "$T-strip" --strip-all "$f"; fi
	done
	mkdir -p "$OUT/usr/share/bash-completion/completions"
	cp "$WORK/src/contrib/completion/git-completion.bash" "$OUT/usr/share/bash-completion/completions/git"
	say stage "$OUT ($(du -sh "$OUT" | cut -f1))"
}

# ---- stage: verify ------------------------------------------------------------
do_verify() {
	for f in usr/bin/git usr/libexec/git-core/git-remote-http; do
		f=$OUT/$f
		[ -f "$f" ] || die "$f is missing"
		"$T-readelf" -h "$f" | grep -q 'Type:.*DYN' || die "$f: not a PIE"
		need=$("$T-readelf" -dW "$f" | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p' | tr '\n' ' ')
		[ "$need" = "libc.so " ] || die "$f needs $need"
	done
	[ -e "$OUT/usr/libexec/git-core/git-remote-https" ] || die "no git-remote-https"
	bad=$(find "$OUT" -type l ! -exec test -e {} \; -print)
	[ -z "$bad" ] || die "dangling links: $bad"
	say verify "$GIT ok"
}

CURLSRC=$(sed -n 's/^CURL_VER=.*:-\([0-9.]*\)}$/curl-\1/p' "$REPO/usr/ports/curl/build.sh")
[ -d "$SRC/$CURLSRC/include/curl" ] || die "no curl sources in $SRC -- run \`make curl\` first"

case " all $STAGES " in *" $STAGE "*) ;; *) die "unknown stage $STAGE (try: list)" ;; esac
mkdir -p "$WORK"
if [ "$STAGE" = all ]; then
	for s in $STAGES; do (do_"$s"); done
else
	do_"$STAGE"
fi
