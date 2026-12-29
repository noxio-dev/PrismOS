#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# The tools the graphical ports run while they are built, for the dev image:
#   msgfmt           merges the translations into the .desktop files (msgfmt.py)
#   m4, bison, flex  Mesa and twm
#   mako, markupsafe, yaml, packaging
#                    the Python modules of Mesa's scripts, as they come
#   svg2png          XFCE's pictures: svg2png.cpp on LunaSVG, under the names
#                    rsvg-convert and gtk-encode-symbolic-svg
#
# Usage:
#   sh usr/ports/devtools/build.sh [--jobs n] [stage <name>|list]
#
# Requirements: `make mlibc` and the C++ runtime; curl, tar, sha256sum, m4 and a
# host cc.
set -e

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
export PRISM_PREFIX="$REPO/build/toolchain/usr"
PORT=$REPO/usr/ports/devtools
SRC=$REPO/build/devtools-src
WORK=$REPO/build/devtools-native
OUT=$REPO/build/devtools-out
CC="sh $REPO/usr/ports/git/cc"
T=$PRISM_PREFIX/bin/x86_64-prismos
L=$PRISM_PREFIX/x86_64-prismos
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8
M4=m4-1.4.20
BISON=bison-3.8.2
FLEX=flex-2.6.4
MAKO=mako-1.4.3
MARKUPSAFE=markupsafe-3.0.4
PYYAML=pyyaml-6.0.3
PACKAGING=packaging-26.0
LUNASVG=lunasvg-3.5.0
PYDIR=usr/lib/python3.14/site-packages
STAGE=all

while [ $# -gt 0 ]; do
	case "$1" in
	--jobs) JOBS=$2; shift 2 ;;
	stage)  STAGE=$2; shift 2 ;;
	list)   echo "fetch m4 bison flex svg stage verify"; exit 0 ;;
	*) echo "usage: $0 [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
	esac
done

say() { printf '[devtools/%s] %s\n' "$1" "$2"; }
die() { echo "usr/ports/devtools: $1" >&2; exit 1; }

[ -x "$T-g++" ] || die "no toolchain -- run \`make mlibc\` first"

fetch() { # file url sha256
	if [ ! -f "$SRC/$1" ] || [ "$(sha256sum "$SRC/$1" | cut -d' ' -f1)" != "$3" ]; then
		say fetch "$1"
		curl -sS -fL --retry 3 -o "$SRC/$1.part" "$2" || { rm -f "$SRC/$1.part"; die "$1: the download failed"; }
		[ "$(sha256sum "$SRC/$1.part" | cut -d' ' -f1)" = "$3" ] || { rm -f "$SRC/$1.part"; die "$1: its SHA-256 is not $3"; }
		mv "$SRC/$1.part" "$SRC/$1"
	fi
	[ -d "$SRC/${1%.tar.*}" ] || tar xf "$SRC/$1" -C "$SRC"
}

do_fetch() {
	pypi=https://files.pythonhosted.org/packages/source
	mkdir -p "$SRC"
	fetch $M4.tar.xz https://ftp.gnu.org/gnu/m4/$M4.tar.xz \
		e236ea3a1ccf5f6c270b1c4bb60726f371fa49459a8eaaebc90b216b328daf2b
	fetch $BISON.tar.xz https://ftp.gnu.org/gnu/bison/$BISON.tar.xz \
		9bba0214ccf7f1079c5d59210045227bcf619519840ebfa80cd3849cff5a5bf2
	fetch $FLEX.tar.gz https://github.com/westes/flex/releases/download/v${FLEX#*-}/$FLEX.tar.gz \
		e87aae032bf07c26f85ac0ed3250998c37621d95f8bd748b31f15b33c45ee995
	fetch $MAKO.tar.gz $pypi/m/mako/$MAKO.tar.gz \
		cd6537fe88d5fec315c55c2f8529bc4ce7a9a352ad7db3eeaa6a66e2dd4ec37a
	fetch $MARKUPSAFE.tar.gz $pypi/m/markupsafe/$MARKUPSAFE.tar.gz \
		2e9ad7dd851bf45fab9f75cbff4cb493fee9979e8d8c7c9c3ee119022518edd6
	fetch $PYYAML.tar.gz $pypi/p/pyyaml/$PYYAML.tar.gz \
		d76623373421df22fb4cf8817020cbb7ef15c725b9d5e45f17e189bfc384190f
	fetch $PACKAGING.tar.gz $pypi/p/packaging/$PACKAGING.tar.gz \
		00243ae351a257117b6a241061796684b084ed1c516a08c48a3f7e147a9d80b4
	fetch $LUNASVG.tar.gz https://github.com/sammycage/lunasvg/archive/refs/tags/v${LUNASVG#*-}.tar.gz \
		1abf1472ee6c4d19797916e8cc3c2e4b628e0d81178ffac60bdb0d457e32c690
}

# --build is not --host: configure then runs nothing of what it compiles, and
# PrismOS gets the answers Linux gets.
build() { # name srcdir configure-args...
	b=$WORK/$1; src=$SRC/$2; name=$1; shift 2
	rm -rf "$b"; mkdir -p "$b"
	say "$name" "configure, make -j$JOBS"
	(cd "$b" && CC="$CC" CFLAGS="-O2" AR="$T-ar" RANLIB="$T-ranlib" STRIP="$T-strip" \
		sh "$src/configure" --build=x86_64-unknown-elf \
		--host=x86_64-linux --prefix=/usr --disable-nls "$@" \
		> configure.log 2>&1) || { tail -30 "$b/configure.log"; die "$name: configure"; }
	make -C "$b" -j"$JOBS" MAKEINFO=: HELP2MAN=: > "$b/make.log" 2>&1 \
		|| { grep -E 'error|undefined|\*\*\*' "$b/make.log" | head -30; die "$name: make"; }
}

# gnulib asks mlibc for a locale's name as it asks musl
do_m4() {
	sed -i 's/defined __linux__ && HAVE_LANGINFO_H/HAVE_LANGINFO_H/' "$SRC/$M4/lib/getlocalename_l-unsafe.c"
	build m4 $M4
}
do_bison() { build bison $BISON M4=/usr/bin/m4; }
# It makes its scanner with a first flex, built for this machine.
do_flex() {
	# mlibc's freopen gives stdout another descriptor than 1, on which flex and
	# the m4 it starts rely; and its fseek, on a pipe, leaves an error on stdout,
	# which flex then does not close: all wait for ever
	if ! grep -q reopen_stdout "$SRC/$FLEX/src/flexdef.h"; then
		sed -i 's/freopen (\(.*\), "w+*", stdout)/reopen_stdout (\1)/' "$SRC/$FLEX/src/main.c" "$SRC/$FLEX/src/filter.c"
		sed -i 's/fseek (stdout, 0, SEEK_CUR);/& clearerr (stdout);/' "$SRC/$FLEX/src/filter.c"
		sed -i 's/^#include "flexint.h"/&\nextern FILE *reopen_stdout(const char *path);/' "$SRC/$FLEX/src/flexdef.h"
		cat >> "$SRC/$FLEX/src/misc.c" <<-'END'

			#include <fcntl.h>
			FILE *reopen_stdout(const char *path)
			{
				int fd = open(path, O_RDWR | O_CREAT | O_TRUNC, 0666);

				fflush(stdout);
				if (fd < 0 || dup2(fd, 1) < 0)
					return NULL;
				if (fd != 1)
					close(fd);
				return stdout;
			}
		END
	fi
	build flex $FLEX M4=/usr/bin/m4 CC_FOR_BUILD="cc -std=gnu17" CPPFLAGS=-D_GNU_SOURCE \
		--disable-shared ac_cv_func_malloc_0_nonnull=yes ac_cv_func_realloc_0_nonnull=yes
}

do_svg() {
	b=$WORK/svg; s=$SRC/$LUNASVG
	rm -rf "$b"; mkdir -p "$b"
	say svg "compile, -j$JOBS"
	# __linux__: only to look for the fonts in /usr/share/fonts
	inc="-D__linux__ -I$s/include -I$s/plutovg/include -DLUNASVG_BUILD -DLUNASVG_BUILD_STATIC -DPLUTOVG_BUILD -DPLUTOVG_BUILD_STATIC"
	# shellcheck disable=SC2086
	for f in "$s"/plutovg/source/*.c "$s"/source/*.cpp "$PORT/svg2png.cpp"; do echo "$f"; done |
		xargs -P "$JOBS" -I{} sh -c 'o=$1/$(basename "$3").o; t=$2; f=$3; shift 3
			case $f in
			*.c) exec "$t-gcc" -std=gnu11 "$@" -c "$f" -o "$o" ;;
			*)   exec "$t-g++" -std=c++17 "$@" -c "$f" -o "$o" ;;
			esac' sh "$b" "$T" {} -O2 -fPIE -ffunction-sections $inc \
		|| die "svg: compile"
	"$T-g++" -pie -o "$b/svg2png" "$b"/*.o -Wl,-rpath-link,"$L/usr/lib:$L/lib" \
		-Wl,--gc-sections,-z,now,-z,separate-code,-z,max-page-size=4096,-z,noexecstack,-z,norelro \
		|| die "svg: link"
}

do_stage() {
	rm -rf "$OUT"; mkdir -p "$OUT/usr/bin" "$OUT/usr/lib" "$OUT/usr/include" "$OUT/$PYDIR"
	install -m 755 "$PORT/msgfmt.py" "$OUT/usr/bin/msgfmt"
	for f in m4/src/m4 bison/src/bison flex/src/flex svg/svg2png; do
		"$T-strip" --strip-all -o "$OUT/usr/bin/${f##*/}" "$WORK/$f"
		chmod 755 "$OUT/usr/bin/${f##*/}"
	done
	ln -s svg2png "$OUT/usr/bin/rsvg-convert"
	ln -s svg2png "$OUT/usr/bin/gtk-encode-symbolic-svg"
	mkdir -p "$OUT/usr/share/bison"
	cp -R "$SRC/$BISON/data/." "$OUT/usr/share/bison/"
	rm -f "$OUT/usr/share/bison/local.mk"
	printf '#!/bin/sh\nexec bison -y "$@"\n' > "$OUT/usr/bin/yacc"; chmod 755 "$OUT/usr/bin/yacc"
	cp "$WORK/flex/src/.libs/libfl.a" "$OUT/usr/lib/"
	cp "$SRC/$FLEX/src/FlexLexer.h" "$OUT/usr/include/"
	cp -R "$SRC/$MAKO/mako" "$SRC/$MARKUPSAFE/src/markupsafe" "$SRC/$PYYAML/lib/yaml" \
		"$SRC/$PACKAGING/src/packaging" "$OUT/$PYDIR/"
	# markupsafe does without its C half
	rm -f "$OUT/$PYDIR"/markupsafe/_speedups.*
	find "$OUT" -name __pycache__ -prune -exec rm -rf {} +
	say stage "$OUT"
}

do_verify() {
	for f in m4 bison flex svg2png; do
		"$T-readelf" -d "$OUT/usr/bin/$f" | sed -n 's/.*NEEDED.*\[\(.*\)\]/\1/p' | while read -r l; do
			case $f:$l in *:libc.so|*:libpthread.so|svg2png:libstdc++.so.6|svg2png:libgcc_s.so.1|svg2png:libm.so) ;;
			*) die "$f needs $l" ;; esac
		done || exit 1
	done
	say verify "ok, $(du -sh "$OUT" | cut -f1)"
}

case "$STAGE" in
	all)    do_fetch; do_m4; do_bison; do_flex; do_svg; do_stage; do_verify ;;
	fetch|m4|bison|flex|svg|stage|verify) "do_$STAGE" ;;
	*) echo "unknown stage: $STAGE (try: list)" >&2; exit 2 ;;
esac
