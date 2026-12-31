#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# The Perl port: perl for x86_64-prismos with its library, for the build of
# OpenSSL on PrismOS.  Its C modules are linked in.
#
# Perl's Configure runs what it compiles, so it only works on PrismOS.  Its
# answers are kept in config.sh, and both builds start from them: the one on
# PrismOS, and the one on Linux, where a perl of the same version built for
# the host runs Perl's own build scripts.
#
# Usage:
#   sh usr/ports/perl/build.sh                 # every stage
#   sh usr/ports/perl/build.sh stage <name>    # one stage
#   sh usr/ports/perl/build.sh stage configure # on PrismOS: renew config.sh
#   sh usr/ports/perl/build.sh list
#
# Requirements: `make mlibc`, and curl, tar (xz), sha256sum and, on Linux, a
# host compiler.
set -e

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
PORT=$REPO/usr/ports/perl
PREFIX=$REPO/build/toolchain/usr
SRC=$REPO/build/toolchain-src
WORK=$REPO/build/perl-native
OUT=$REPO/build/perl-out/root
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8
STAGE=all
STAGES="fetch host build stage verify"

PERL=perl-5.44.0
PERL_SHA256=505cf43912e9480495c344c70260452e32aa2a73c546a026b3f100053b23ce91

while [ $# -gt 0 ]; do
	case "$1" in
	--jobs) JOBS=$2; shift 2 ;;
	stage)  STAGE=$2; shift 2 ;;
	list)   echo "$STAGES configure"; exit 0 ;;
	*) echo "usage: $0 [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
	esac
done

say() { printf '[perl/%s] %s\n' "$1" "$2"; }
die() { echo "usr/ports/perl: $*" >&2; exit 1; }
run() { # log command...
	log=$WORK/$1.log
	shift
	"$@" > "$log" 2>&1 || { tail -40 "$log"; die "failed: $* (see $log)"; }
}
native() { [ "$(uname -s)" = PrismOS ]; }

T=$PREFIX/bin/x86_64-prismos
[ -f "$PREFIX/x86_64-prismos/usr/lib/libc.a" ] || die "no libc.a in the sysroot -- run \`make mlibc\` first"

# ---- stage: fetch -------------------------------------------------------------
do_fetch() {
	mkdir -p "$SRC"
	f=$SRC/$PERL.tar.xz
	if [ ! -f "$f" ]; then
		say fetch "$PERL.tar.xz"
		curl -sS -fL --retry 3 -o "$f.part" "https://www.cpan.org/src/5.0/$PERL.tar.xz" || die "cannot download $PERL"
		mv "$f.part" "$f"
	fi
	echo "$PERL_SHA256  $f" | sha256sum -c - > /dev/null || die "$f: wrong sha256, remove it and try again"
}

unpack() { # directory: a fresh source tree there
	rm -rf "$1" "$WORK/$PERL"
	mkdir -p "$WORK"
	tar xf "$SRC/$PERL.tar.xz" -C "$WORK"
	mv "$WORK/$PERL" "$1"
	cp "$PORT/prismos.sh" "$1/hints/prismos.sh"
}

# ---- stage: host --------------------------------------------------------------
do_host() {
	native && return 0
	[ -x "$WORK/host/miniperl" ] && [ -x "$WORK/host/generate_uudmap" ] && return 0
	say host "miniperl for the build scripts"
	unpack "$WORK/host"
	cd "$WORK/host"
	run host-configure env -u CC sh Configure -des -Dman1dir=none -Dman3dir=none
	run host-make make -j"$JOBS" miniperl generate_uudmap
}

# ---- stage: configure (PrismOS) -----------------------------------------------
do_configure() {
	native || die "configure: only on PrismOS"
	unpack "$WORK/src"
	cd "$WORK/src"
	say configure "$PERL"
	run configure sh Configure -des -Dosname=prismos -Dprefix=/usr -Dman1dir=none -Dman3dir=none \
		-Uusedl -Uuselocale -Dcf_by=prismos -Dcf_email=root@localhost -Dperladmin=root@localhost \
		-Dmyhostname=prismos -Dmydomain=.local
	# no traces of the machine it ran on
	sed -e "s|^full_ar=.*|full_ar='ar'|" -e "s|^myuname=.*|myuname='prismos'|" \
		-e "s|^cf_time=.*|cf_time=''|" -e "s|$WORK/src|.|g" config.sh > "$PORT/config.sh"
}

# ---- stage: build -------------------------------------------------------------
# config.sh says gcc and cpp, the names the installed perl goes by; here they
# lead to the PIE compiler of the git port.  ar is the system's (the cross ar
# and ld may be scripts that call it).
do_build() {
	[ -f "$SRC/$PERL.tar.xz" ] || do_fetch
	rm -rf "$WORK/bin"
	mkdir -p "$WORK/bin"
	printf '#!/bin/sh\nPRISM_PREFIX="%s" exec sh "%s" "$@"\n' "$PREFIX" "$REPO/usr/ports/git/cc" > "$WORK/bin/gcc"
	printf '#!/bin/sh\nexec "%s-gcc" -E "$@"\n' "$T" > "$WORK/bin/cpp"
	chmod 755 "$WORK/bin/gcc" "$WORK/bin/cpp"
	host=
	native || host=$WORK/host
	unpack "$WORK/src"
	cd "$WORK/src"
	sed -e "s|^hostperl=.*|hostperl='${host:+$host/miniperl}'|" \
		-e "s|^hostgenerate=.*|hostgenerate='${host:+$host/generate_uudmap}'|" \
		-e "s|^sysroot=.*|sysroot='${host:+$PREFIX/x86_64-prismos}'|" "$PORT/config.sh" > config.sh
	say build "$PERL"
	PATH=$WORK/bin:$PATH
	export PATH
	run setup sh Configure -S
	run build make -j"$JOBS" perl
	if ! native; then # ./perl runs the last scripts: the host's does it here
		mv perl perl.prismos
		cp "$host/miniperl" perl
	fi
	run depend make -j1 makefile # alone: with others, two makes link generate_uudmap at once
	run build2 make -j"$JOBS"
	native || mv perl.prismos perl
}

# ---- stage: stage -------------------------------------------------------------
do_stage() {
	PATH=$WORK/bin:$PATH
	export PATH
	rm -rf "$OUT"
	mkdir -p "$OUT"
	cd "$WORK/src"
	run install make install.perl DESTDIR="$OUT"
	chmod -R u+w "$OUT" # its libraries come read-only
	# Out: the manual, and the archives that serve to link another perl.
	find "$OUT" \( -name '*.pod' -o -name '*.a' \) -type f -exec rm -f {} +
	find "$OUT" -name .packlist -exec rm -f {} +
	sed -i -e "s|^hostperl=.*|hostperl=''|" -e "s|^hostgenerate=.*|hostgenerate=''|" -e "s|^sysroot=.*|sysroot=''|" \
		"$OUT/usr/lib/perl5/${PERL#perl-}/x86_64-prismos/Config_heavy.pl"
	"$T-strip" --strip-all "$OUT/usr/bin/perl"
	ln -sf perl "$OUT/usr/bin/$(echo "$PERL" | tr -d -)"
	say stage "$OUT ($(du -sh "$OUT" | cut -f1))"
}

# ---- stage: verify ------------------------------------------------------------
do_verify() {
	f=$OUT/usr/bin/perl
	lib=$OUT/usr/lib/perl5/${PERL#perl-}
	"$T-readelf" -h "$f" | grep -q 'Type:.*DYN' || die "$f: not a PIE"
	need=$("$T-readelf" -dW "$f" | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p' | tr '\n' ' ')
	[ "$need" = "libc.so " ] || die "$f needs $need"
	for m in strict.pm FindBin.pm x86_64-prismos/Config.pm x86_64-prismos/POSIX.pm; do
		[ -f "$lib/$m" ] || [ "$m" = ] || die "no $m"
	done
	# PrismOS numbers its errors like Linux; a wrong header would leave few
	n=$(grep -c '^	E[A-Z0-9]* => ' "$lib/x86_64-prismos/Errno.pm")
	[ "$n" -gt 100 ] || die "Errno.pm has $n errors only"
	if grep -rlF "$REPO" "$OUT" | grep .; then die "these name the build directory"; fi
	! native || [ "$("$f" -I"$lib" -I"$lib/x86_64-prismos" -MPOSIX -e 'print floor(41.5) + 1')" = 42 ] || die "perl does not run"
	say verify "$PERL ok"
}

case " all configure $STAGES " in *" $STAGE "*) ;; *) die "unknown stage $STAGE (try: list)" ;; esac
mkdir -p "$WORK"
if [ "$STAGE" = all ]; then
	for s in $STAGES; do (do_"$s"); done
else
	do_"$STAGE"
fi
