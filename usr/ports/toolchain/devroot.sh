#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# devroot.sh - phase 4.5: stage the "dev" root tree.
#
# The dev image is the normal image plus the target sysroot, embedded in the
# root file system the way a native toolchain expects to find it (phase 5):
#
#   /usr/include                    mlibc headers + the Linux-shaped kernel headers
#   /usr/include/c++/<ver>          libstdc++ headers (and the target bits)
#   /usr/lib/{Scrt1,crt1,crti,crtn}.o, libc.a, libm.a, ...   the crt sandwich + static libc
#   /usr/lib/gcc/x86_64-prismos/<ver>/
#       libgcc.a, libgcc_eh.a, crtbegin*.o, crtend*.o, include/   what the gcc driver asks for
#   /usr/lib/libstdc++.a            static C++ runtime, when the port built it
#   /usr/share/prismos/dev-image    marker: "sysroot=/ gcc=<ver>" (phase 5 reads it)
#
# On the image the sysroot IS "/": a native gcc configured --with-sysroot=/
# finds <stdio.h> in /usr/include and crt1.o in /usr/lib with no -B / -isystem.
# The shared half (ld.so, libc.so, libstdc++.so.6, libgcc_s.so.1) is already
# installed by `make root`; this script only adds the development half.
#
# usage: devroot.sh <toolchain-prefix> <root-tree> <dev-tree> [<gcc-native-out> [<rustc-dist> [<imgtools-out> [<meson-out> [<perl-out>]]]]]
#   <toolchain-prefix>  build/toolchain/usr  (holds x86_64-prismos/ and bin/)
#   <root-tree>         build/root           (the tree `make root` produced)
#   <dev-tree>          build/root-dev       (written; replaced when present)
#   <gcc-native-out>    build/gcc-native-out (phase 5.2: cc1, cc1plus, gcc, g++ ...; optional)
#   <rustc-dist>        build/rustc-prismos/dist (rustc, rust-ld, std, cargo; optional)
#   <imgtools-out>      build/imgtools-out   (mke2fs, debugfs, mkfs.fat, mtools; optional)
#   <meson-out>         build/meson-out      (meson, ninja; optional)
#   <perl-out>          build/perl-out/root  (perl and its library; optional)

set -eu

PREFIX=${1:?toolchain prefix}
ROOT=${2:?root tree}
DEV=${3:?dev tree}
NATIVE=${4:-}
RUSTC=${5:-}
IMGTOOLS=${6:-}
MESON=${7:-}
PERL=${8:-}

TARGET=x86_64-prismos
SYSROOT=$PREFIX/$TARGET
BIN=$PREFIX/bin

say()  { printf '  %-8s %s\n' "$1" "$2"; }
fail() { printf 'devroot: %s\n' "$*" >&2; exit 1; }

[ -d "$SYSROOT/usr/include" ] || fail "$SYSROOT/usr/include missing (run \`make mlibc\`)"
[ -f "$SYSROOT/usr/lib/libc.a" ] || fail "$SYSROOT/usr/lib/libc.a missing (run \`make mlibc\`)"
[ -f "$ROOT/boot/kernel/kernel" ] || fail "$ROOT is not a root tree (run \`make root\`)"

# --- ask the compiler, not a guess, where libgcc and the crtbegin/end live ----
CC=$BIN/$TARGET-gcc
if [ -x "$CC" ]; then
	LIBGCC=$("$CC" -print-libgcc-file-name)
	GCCDIR=$(dirname "$LIBGCC")
	GCCVER=$("$CC" -dumpversion)
else
	# bootstrap wrappers: no real gcc driver.  Fall back to the host gcc's
	# tree of the same name, which is where the wrappers get libgcc from.
	LIBGCC=
	GCCDIR=
	GCCVER=unknown
fi
[ -n "$GCCDIR" ] && [ -f "$LIBGCC" ] \
	|| fail "no real cross gcc at $CC (run \`sh ports/toolchain/build.sh\`): the dev image needs libgcc.a and crtbegin/crtend"

# --- fresh tree: a copy of the normal root ---------------------------------------
rm -rf "$DEV"
mkdir -p "$DEV"
cp -a "$ROOT"/. "$DEV"/

# --- headers -------------------------------------------------------------------
mkdir -p "$DEV/usr/include"
cp -a "$SYSROOT/usr/include"/. "$DEV/usr/include"/
n_hdr=$(find "$DEV/usr/include" -type f | wc -l)
say headers "$n_hdr files in /usr/include"

# libstdc++'s headers live under the sysroot (or beside it) as include/c++/<ver>
CXXINC=
for d in "$SYSROOT/usr/include/c++" "$SYSROOT/include/c++" "$PREFIX/include/c++"; do
	[ -d "$d" ] && { CXXINC=$d; break; }
done
if [ -n "$CXXINC" ] && [ "$CXXINC" != "$SYSROOT/usr/include/c++" ]; then
	mkdir -p "$DEV/usr/include/c++"
	cp -a "$CXXINC"/. "$DEV/usr/include/c++"/
fi
if [ -d "$DEV/usr/include/c++" ]; then
	say c++ "libstdc++ headers: $(ls "$DEV/usr/include/c++" | tr '\n' ' ')"
else
	say c++ "no libstdc++ headers found (run \`make cxx\`): C only"
fi

# --- the static half of the C library + the crt sandwich ------------------------
mkdir -p "$DEV/usr/lib"
for f in Scrt1.o crt1.o rcrt1.o crti.o crtn.o libc.a libm.a libpthread.a libdl.a \
         librt.a libutil.a libcrypt.a libresolv.a libpthread.a; do
	[ -f "$SYSROOT/usr/lib/$f" ] && cp -a "$SYSROOT/usr/lib/$f" "$DEV/usr/lib/$f"
done
[ -f "$DEV/usr/lib/libc.a" ] || fail "libc.a did not reach the dev tree"
for f in Scrt1.o crti.o crtn.o; do
	[ -f "$DEV/usr/lib/$f" ] || fail "crt object $f missing in the sysroot"
done
say libc "libc.a + $(ls "$DEV"/usr/lib/*crt*.o | wc -l) crt objects in /usr/lib"

# --- the gcc side: libgcc.a, libgcc_eh.a, crtbegin*/crtend*, its own include/ ---
GCCDEV=$DEV/usr/lib/gcc/$TARGET/$GCCVER
mkdir -p "$GCCDEV"
for f in libgcc.a libgcc_eh.a libgcov.a crtbegin.o crtbeginS.o crtbeginT.o \
         crtend.o crtendS.o crtfastmath.o; do
	[ -f "$GCCDIR/$f" ] && cp -a "$GCCDIR/$f" "$GCCDEV/$f"
done
[ -d "$GCCDIR/include" ] && mkdir -p "$GCCDEV/include" && cp -a "$GCCDIR/include"/. "$GCCDEV/include"/
for f in libgcc.a crtbeginS.o crtendS.o; do
	[ -f "$GCCDEV/$f" ] || fail "$f missing under $GCCDEV (the driver links with it)"
done
say gcc "libgcc + crtbegin/end in /usr/lib/gcc/$TARGET/$GCCVER"

# libstdc++'s static archive and the shared-libs' linker names, when present
for f in libstdc++.a libsupc++.a libstdc++.so libgcc_s.so; do
	for d in "$GCCDIR" "$GCCDIR/.." "$SYSROOT/usr/lib" "$PREFIX/$TARGET/lib"; do
		[ -f "$d/$f" ] && { cp -a "$d/$f" "$DEV/usr/lib/$f"; break; }
	done
done
# the toolchain's link names libstdc++.so.6.0.33, the image has libstdc++.so.6
[ ! -e "$DEV/usr/lib/libstdc++.so.6" ] || ln -sfn libstdc++.so.6 "$DEV/usr/lib/libstdc++.so"

# --- a stripped-nothing copy would not fit the root: strip the archives' objects --
STRIP=$BIN/$TARGET-strip
if [ -x "$STRIP" ]; then
	for a in "$DEV"/usr/lib/*.a "$GCCDEV"/*.a; do
		[ -f "$a" ] && "$STRIP" --strip-debug "$a" 2>/dev/null || true
	done
	say strip "archives stripped of debug info"
fi

# --- the marker phase 5 checks first ----------------------------------------------
mkdir -p "$DEV/usr/share/prismos"
printf 'sysroot=/\ntarget=%s\ngcc=%s\n' "$TARGET" "$GCCVER" > "$DEV/usr/share/prismos/dev-image"

# --- phase 5.2: the native gcc (cc1, cc1plus, collect2, gcc, g++, cpp) ----------
# Merged over the tree: /usr/bin/{gcc,g++,cpp,cc,c++}, /usr/libexec/gcc/...,
# gcc's own include/ (already copied from the cross one above; the native
# install's copy wins) and the proof's sources.
if [ -n "$NATIVE" ] && [ -d "$NATIVE/usr" ]; then
	cp -a "$NATIVE/usr"/. "$DEV/usr"/
	[ -x "$DEV/usr/bin/gcc" ] && [ -x "$DEV/usr/bin/g++" ] \
		|| fail "$NATIVE holds no usr/bin/gcc + g++"
	ls "$DEV"/usr/libexec/gcc/$TARGET/*/cc1 "$DEV"/usr/libexec/gcc/$TARGET/*/cc1plus >/dev/null \
		|| fail "$NATIVE holds no cc1 / cc1plus under usr/libexec/gcc/$TARGET"
	printf 'native-gcc=yes\n' >> "$DEV/usr/share/prismos/dev-image"
	say native "gcc, g++, cc1, cc1plus merged from $NATIVE"
	# The native driver's built-in specs link no unwinder for a C++ program
	# (undefined _Unwind_* from libstdc++.a); the cross driver, built with the
	# shared libgcc, links -lgcc_s.  gcc reads a `specs` file from its own
	# library directory and a section in it REPLACES the built-in one, so only
	# the cross gcc's `*libgcc:` section goes there: copying the whole dump
	# would also bring the cross driver's startfile choice (crt1.o, it is not
	# PIE by default) over the native one (Scrt1.o).
	"$CC" -dumpspecs | awk 'BEGIN { RS = ""; ORS = "\n\n" } /^\*libgcc:\n/ { print }' > "$GCCDEV/specs"
	grep -q -e '-lgcc_s' "$GCCDEV/specs" \
		|| fail "no *libgcc section linking -lgcc_s in the cross gcc's specs (the cross driver was built without the shared libgcc)"
	say native "*libgcc spec from the cross gcc (-lgcc_s) in $GCCDEV/specs"
fi

# --- rustc, its linker script and std, when the port's rustc stage built them ---
if [ -n "$RUSTC" ] && [ -x "$RUSTC/usr/bin/rustc" ]; then
	cp -a "$RUSTC/usr"/. "$DEV/usr"/
	[ -d "$RUSTC/root" ] && cp -a "$RUSTC/root"/. "$DEV/root"/
	printf 'rustc=yes\n' >> "$DEV/usr/share/prismos/dev-image"
	say rustc "$(ls "$RUSTC/usr/bin" | tr '\n' ' ')and std merged from $RUSTC"
fi

# --- the tools tools/mkimage.py runs ---------------------------------------------
if [ -n "$IMGTOOLS" ] && [ -x "$IMGTOOLS/usr/bin/mke2fs" ]; then
	cp -a "$IMGTOOLS"/. "$DEV"/
	say imgtools "$(find "$IMGTOOLS/usr/bin" -type f -exec basename {} \; | sort | tr '\n' ' ')"
fi

# --- meson and ninja, and the prefixed names a build for PrismOS asks for ----------
if [ -n "$MESON" ] && [ -x "$MESON/usr/bin/ninja" ]; then
	cp -a "$MESON"/. "$DEV"/
	say meson "meson and ninja merged from $MESON"
fi

# --- perl, for OpenSSL's Configure --------------------------------------------------
if [ -n "$PERL" ] && [ -x "$PERL/usr/bin/perl" ]; then
	cp -a "$PERL"/. "$DEV"/
	say perl "perl merged from $PERL"
fi

for t in ar as ld nm objcopy objdump ranlib readelf strip; do
	[ -e "$DEV/usr/bin/$t" ] && ln -sf "$t" "$DEV/usr/bin/$TARGET-$t"
done

# --- size: report it; the image's root partition is DEV_ROOT_SIZE in the Makefile --
used_kib=$(du -sk "$DEV" | cut -f1)
say size "dev tree: $((used_kib / 1024)) MiB"

# --- sanity: a program that includes <stdio.h> and links the crt sandwich can be
# built from the DEV tree alone, with the sysroot pointed at it ----------------------
if [ -x "$CC" ]; then
	T=$(mktemp -d)
	trap 'rm -rf "$T"' EXIT
	printf '#include <stdio.h>\nint main(void){puts("dev");return 0;}\n' > "$T/t.c"
	if "$CC" --sysroot="$DEV" -fPIE -c "$T/t.c" -o "$T/t.o" 2>"$T/err"; then
		say verify "<stdio.h> resolves from the embedded sysroot"
	else
		cat "$T/err" >&2
		fail "the dev tree does not satisfy a native compile of <stdio.h>"
	fi
fi

say dev "$DEV ready"