#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# xkbcomp + xkeyboard-config, docs/XORG.md section 3, step 4: what the X server
# needs to build a keymap.  At start-up Xorg execs `xkbcomp` to compile the
# virtual core keyboard's keymap from /usr/share/X11/xkb (rules/evdev,
# keycodes/, symbols/ ...); without both, the server stops with
# "Failed to activate virtual core keyboard" even with no input device (M4).
#
#   xkbcomp          1.4.7, autotools, cross-built for x86_64-prismos as a
#                    static PIE through ports/libdrm/prism-cc.  It links
#                    libX11 and libxkbfile (`make xcore`, `make xkbcvtfile`
#                    first); the .pc files do not carry the static closure
#                    (libxcb, libXau), so the link line comes from
#                    `pkg-config --static`.
#   xkeyboard-config 2.43, data only (no code): built with the HOST's meson
#                    into a DESTDIR, no cross file.
#
# Result: build/xkbcomp-out/root, a tree for the image:
#   usr/bin/xkbcomp   usr/share/X11/xkb/{rules,keycodes,types,compat,symbols,geometry}
#   var/lib/xkb/      (the server's xkb_output_dir, writable at run time)
# Nothing is installed into the mlibc sysroot or the image by this script.
#
# Usage:
#   sh ports/xkbcomp/build.sh               # every stage, in order
#   sh ports/xkbcomp/build.sh stage <name>  # fetch xkbcomp data verify
#   sh ports/xkbcomp/build.sh list
#
# Environment / flags: --prefix --src --sysroot --jobs, XKBCOMP_VER (1.4.7),
#   XKBCONFIG_VER (2.43), XORG_MIRROR.
set -e

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
PREFIX=$REPO/build/toolchain/usr
SRC=$REPO/build/xorg-src
SYSROOT=$REPO/build/xorg-native/sysroot
OUT=$REPO/build/xkbcomp-out
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8
XKBCOMP_VER=${XKBCOMP_VER:-1.4.7}
XKBCONFIG_VER=${XKBCONFIG_VER:-2.43}
XORG_MIRROR=${XORG_MIRROR:-https://xorg.freedesktop.org/releases/individual}
XORG_MIRROR2=${XORG_MIRROR2:-https://www.x.org/releases/individual}
TARGET=x86_64-prismos
STAGE=all

while [ $# -gt 0 ]; do
	case "$1" in
	--prefix)  PREFIX=$2; shift 2 ;;
	--src)     SRC=$2; shift 2 ;;
	--sysroot) SYSROOT=$2; shift 2 ;;
	--jobs)    JOBS=$2; shift 2 ;;
	stage)     STAGE=$2; shift 2 ;;
	list)      echo "fetch xkbcomp data verify"; exit 0 ;;
	*) echo "usage: $0 [--prefix dir] [--src dir] [--sysroot dir] [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
	esac
done

SYSROOT_T=$PREFIX/x86_64-prismos
CC=$REPO/usr/ports/libdrm/prism-cc
KD=xkbcomp-$XKBCOMP_VER
CD=xkeyboard-config-$XKBCONFIG_VER
ROOT=$OUT/root
WORK=$OUT/obj
say() { printf '[xkbcomp/%s] %s\n' "$1" "$2"; }
die() { echo "ports/xkbcomp: $*" >&2; exit 1; }

fetch_tar() { # file url [url ...]
	f=$1
	shift
	for url in "$@"; do
		for resume in "-C -" "" ""; do
			if curl -sS -fL --retry 3 $resume -o "$f.part" "$url" && tar tf "$f.part" >/dev/null 2>&1; then
				mv "$f.part" "$f"
				return 0
			fi
			rm -f "$f.part"
			sleep 2
		done
	done
	die "$f: the download failed or is not a tarball (drop it into $SRC by hand to go offline)"
}

fetch_one() { # dir path-under-mirror
	d=$1; p=$2
	[ -f "$SRC/$d/configure" ] || [ -f "$SRC/$d/meson.build" ] && return 0
	f=
	for ext in tar.xz tar.gz; do
		[ -f "$SRC/$d.$ext" ] && { f=$d.$ext; break; }
	done
	if [ -z "$f" ]; then
		f=$d.tar.xz
		say fetch "$f"
		( cd "$SRC" && fetch_tar "$f" "$XORG_MIRROR/$p/$f" "$XORG_MIRROR2/$p/$f" )
	fi
	say fetch "extracting $f"
	( cd "$SRC" && tar xf "$f" )
}

do_fetch() {
	mkdir -p "$SRC" "$OUT"
	fetch_one "$KD" app
	fetch_one "$CD" data/xkeyboard-config
	[ -f "$SRC/$KD/configure" ] || die "$KD has no configure -- use a release tarball, not a git checkout"
	[ -f "$SRC/$CD/meson.build" ] || die "$CD has no meson.build"
	# config.sub learns the prismos OS word (same sed as ports/xcore)
	for sub in $(find "$SRC/$KD" -name config.sub); do
		grep -q 'prismos\*' "$sub" && continue
		sed -i 's/| serenity\* /| serenity* | prismos* /' "$sub"
		if ! grep -q 'prismos\*' "$sub"; then
			good=
			for cand in "$SRC"/libX11-*/config.sub "$SRC"/libxkbfile-*/config.sub "$SRC"/libXau-*/config.sub; do
				[ -f "$cand" ] && grep -q 'prismos\*' "$cand" && { good=$cand; break; }
			done
			[ -n "$good" ] || die "$sub: no serenity* anchor and no taught config.sub to copy (run \`make xcore\` first)"
			cp "$good" "$sub"
		fi
	done
	say fetch "sources ready ($KD $CD)"
}

need_toolchain() {
	[ -x "$PREFIX/bin/$TARGET-gcc" ] || die "no toolchain in $PREFIX -- run \`make mlibc\` first"
	[ -f "$SYSROOT_T/usr/lib/libc.a" ] || die "no libc.a in $SYSROOT_T -- run \`make mlibc\` first"
	export PRISM_PREFIX=$PREFIX PRISM_PORTSYS=$SYSROOT
	export PATH="$PREFIX/bin:$PATH"
}

# ---- stage: xkbcomp -----------------------------------------------------------
do_xkbcomp() {
	need_toolchain
	[ -f "$SRC/$KD/configure" ] || die "no $SRC/$KD -- run stage fetch first"
	unset PKG_CONFIG_PATH
	export PKG_CONFIG_SYSROOT_DIR=$SYSROOT
	export PKG_CONFIG_LIBDIR=$SYSROOT/usr/share/pkgconfig:$SYSROOT/usr/lib/pkgconfig
	for m in x11 xkbfile xproto; do
		pkg-config --exists "$m" || die "pkg-config cannot find '$m' in $SYSROOT (run \`make xcore\` and \`make xkbcvtfile\`)"
	done
	rm -rf "$WORK/$KD"
	mkdir -p "$WORK/$KD"
	# the static closure of libX11 + libxkbfile (libxcb, libXau ...)
	XKBCOMP_CFLAGS=$(pkg-config --cflags x11 xkbfile)
	XKBCOMP_LIBS=$(pkg-config --static --libs x11 xkbfile)
	export XKBCOMP_CFLAGS XKBCOMP_LIBS
	( cd "$WORK/$KD" \
		&& CC=$CC "$SRC/$KD/configure" --host=$TARGET --build="$(sh "$REPO/usr/ports/toolchain/guess.sh" "$SRC/$KD/config.guess")" \
			--prefix=/usr --disable-selective-werror >configure.log 2>&1 ) \
		|| { tail -n 25 "$WORK/$KD/configure.log" >&2; die "xkbcomp: configure failed (log: $WORK/$KD/configure.log)"; }
	( cd "$WORK/$KD" && make -j"$JOBS" >make.log 2>&1 ) \
		|| { tail -n 25 "$WORK/$KD/make.log" >&2; die "xkbcomp: build failed (log: $WORK/$KD/make.log)"; }
	mkdir -p "$ROOT"
	( cd "$WORK/$KD" && make DESTDIR="$ROOT" install-exec >install.log 2>&1 ) \
		|| { tail -n 25 "$WORK/$KD/install.log" >&2; die "xkbcomp: install failed"; }
	rm -rf "$ROOT/usr/share/man"
	[ -f "$ROOT/usr/bin/xkbcomp" ] || die "no xkbcomp installed under $ROOT/usr/bin"
	say xkbcomp "$ROOT/usr/bin/xkbcomp"
}

# ---- stage: data --------------------------------------------------------------
do_data() {
	command -v meson >/dev/null || die "no meson on the host"
	command -v ninja >/dev/null || die "no ninja on the host"
	[ -f "$SRC/$CD/meson.build" ] || die "no $SRC/$CD -- run stage fetch first"
	opts=
	for kv in xkb-base=/usr/share/X11/xkb compat-rules=true nls=false \
		  xorg-rules-symlinks=false; do
		k=${kv%%=*}
		if grep -q "option('$k'" "$SRC/$CD/meson_options.txt"; then
			opts="$opts -D$kv"
		else
			say data "option '$k' is not in $CD -- skipped"
		fi
	done
	mkdir -p "$WORK" "$ROOT"
	rm -rf "$WORK/$CD"
	# shellcheck disable=SC2086
	meson setup "$WORK/$CD" "$SRC/$CD" --prefix=/usr --datadir=share $opts >"$WORK/data-setup.log" 2>&1 \
		|| { tail -n 25 "$WORK/data-setup.log" >&2; die "xkeyboard-config: meson setup failed"; }
	DESTDIR="$ROOT" meson install -C "$WORK/$CD" >"$WORK/data-install.log" 2>&1 \
		|| { tail -n 25 "$WORK/data-install.log" >&2; die "xkeyboard-config: install failed"; }
	rm -rf "$ROOT/usr/share/man" "$ROOT/usr/share/locale" "$ROOT/usr/share/pkgconfig"
	mkdir -p "$ROOT/var/lib/xkb"
	say data "$ROOT/usr/share/X11/xkb"
}

# ---- stage: verify ------------------------------------------------------------
do_verify() {
	export LC_ALL=C
	X=$ROOT/usr/share/X11/xkb
	fail=0
	need() { d=$1; shift; "$@" >/dev/null 2>&1 || { say verify "FAIL: $d"; fail=1; }; }
	for f in rules/evdev rules/base keycodes/evdev symbols/us types/complete compat/complete; do
		need "$f is installed" test -f "$X/$f"
	done
	need "var/lib/xkb exists" test -d "$ROOT/var/lib/xkb"
	if [ -f "$ROOT/usr/bin/xkbcomp" ]; then
		re=$PREFIX/bin/x86_64-prismos-readelf
		need "xkbcomp is an ELF for x86-64" sh -c "$re -hW \"$ROOT/usr/bin/xkbcomp\" | grep -q 'X86-64'"
		need "xkbcomp has no PT_INTERP (static PIE)" sh -c "! $re -lW \"$ROOT/usr/bin/xkbcomp\" | grep -q INTERP"
	else
		say verify "xkbcomp not built -- skipped"
	fi
	[ "$fail" -eq 0 ] || die "verify failed"
	say verify "xkb data (and xkbcomp when built) are in $ROOT"
}

case "$STAGE" in
	all)     do_fetch; do_xkbcomp; do_data; do_verify ;;
	fetch)   do_fetch ;;
	xkbcomp) do_xkbcomp ;;
	data)    do_data ;;
	verify)  do_verify ;;
	*) echo "unknown stage: $STAGE (try: list)" >&2; exit 2 ;;
esac
