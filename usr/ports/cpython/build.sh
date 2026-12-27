#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# The CPython port: CPython on PrismOS, cross-built for x86_64-prismos
# into a static PIE (prism-cc driver) against the mlibc sysroot.
#
# Cross-compiling CPython requires a host Python interpreter of the same
# major.minor version (PYTHON_FOR_BUILD, e.g. python3.14 for 3.14.x) so
# build-time freeze / bytecode steps can run on the host.  Modules that
# pull heavy optional external libraries (openssl, libffi, sqlite3, bz2,
# lzma, tk) are disabled by default so the core interpreter builds cleanly
# against mlibc first.
#
# Usage:
#   sh ports/cpython/build.sh               # every stage, in order
#   sh ports/cpython/build.sh stage <name>  # one stage
#   sh ports/cpython/build.sh list
#
# Environment / flags:
#   --prefix <dir>    toolchain prefix (default build/toolchain/usr)
#   --src <dir>       sources directory (default build/toolchain-src)
#   --jobs <n>        parallel jobs (default nproc, capped at 8)
#   CPYTHON_VER       default 3.14.10
#   PYTHON_FOR_BUILD  host pythonX.Y matching CPYTHON_VER minor version
#   PYTHON_MIRROR     default https://www.python.org/ftp/python
#   MAX_STAGED        staged size ceiling in bytes (default 32 MiB)
set -e

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
PREFIX=$REPO/build/toolchain/usr
SYSROOT=$PREFIX/x86_64-prismos
SRC=$REPO/build/toolchain-src
WORK=$REPO/build/cpython-native
OUT=$REPO/build/cpython-out
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8

# Staged size ceiling (bytes).  The kernel's loader streams each PT_LOAD
# segment (no more 4 MiB whole-file read), so the real bound is the 64 MiB
# image span (elf.rs: MAX_IMAGE_SPAN); the stage refuses anything above 32 MiB,
# a sanity bound, as ports/binutils does with MAX_STAGED.
MAX_STAGED=${MAX_STAGED:-33554432}
CPYTHON_VER=${CPYTHON_VER:-3.14.10}
PYTHON_MIRROR=${PYTHON_MIRROR:-https://www.python.org/ftp/python}
STAGE=all

while [ $# -gt 0 ]; do
	case "$1" in
	--prefix) PREFIX=$2; SYSROOT=$2/x86_64-prismos; shift 2 ;;
	--src)    SRC=$2; shift 2 ;;
	--jobs)   JOBS=$2; shift 2 ;;
	stage)    STAGE=$2; shift 2 ;;
	list)     echo "fetch cc build stage verify"; exit 0 ;;
	*) echo "usage: $0 [--prefix dir] [--src dir] [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
	esac
done

say() { printf '[cpython/%s] %s\n' "$1" "$2"; }
die() { echo "ports/cpython: $*" >&2; exit 1; }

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
	die "$f: the download failed or is not a tarball"
}

[ -x "$PREFIX/bin/x86_64-prismos-gcc" ] \
	|| die "no toolchain in $PREFIX -- run \`make mlibc\` first"
[ -f "$SYSROOT/usr/lib/libc.a" ] \
	|| die "no libc.a in the sysroot -- run \`make mlibc\` first"

# Teach CPython's configure script how to map prismos* in MACHDEP / host_os
# checks when cross_compiling=yes. Idempotent.
teach_configure() {
    configure=$1

    python3 - "$configure" <<'PY'
import pathlib
import re
import sys

path = pathlib.Path(sys.argv[1])
text = path.read_text()

# 1. Split PrismOS from Linux in the host detection case.
pattern = re.compile(
    r'(?m)^([ \t]*)\*-\*-linux\*(?: \| \*-prismos\*)?\)[ \t]*\n'
    r'[ \t]*ac_sys_system=Linux[ \t]*\n'
    r'[ \t]*;;[ \t]*$'
)

if 'ac_sys_system=PrismOS' not in text:
    replacement = (
        r'\1*-*-prismos*)' + '\n'
        r'\1        ac_sys_system=PrismOS' + '\n'
        r'\1        ;;' + '\n'
        r'\1*-*-linux*)' + '\n'
        r'\1        ac_sys_system=Linux' + '\n'
        r'\1        ;;'
    )
    text, count = pattern.subn(replacement, text, count=1)
    if count != 1:
        raise SystemExit(
            "[configure] Linux/PrismOS detection block not found"
        )
    print("[configure] PrismOS detection patched")
else:
    print("[configure] PrismOS detection already patched")

# 2. Add the PrismOS MACHDEP mapping.
pattern = re.compile(
    r'(?m)^([ \t]*)linux\*\)[ \t]*MACHDEP="linux";;[ \t]*$'
)

if 'prismos*) MACHDEP="prismos";;' not in text:
    match = pattern.search(text)
    if not match:
        raise SystemExit("[configure] MACHDEP Linux mapping not found")

    indent = match.group(1)
    replacement = (
        match.group(0) + '\n'
        + indent + 'prismos*) MACHDEP="prismos";;'
    )
    text = text[:match.start()] + replacement + text[match.end():]
    print("[configure] PrismOS MACHDEP patched")
else:
    print("[configure] PrismOS MACHDEP already patched")

# 3. The host platform (sysconfig's name) is made as on Linux.
if '*-*-linux* | *-prismos*)' not in text:
    pattern = re.compile(r'(?m)^([ \t]*)\*-\*-linux\*\)([ \t]*\n[ \t]*case "\$host_cpu" in)')
    text, count = pattern.subn(r'\1*-*-linux* | *-prismos*)\2', text, count=1)
    if count != 1:
        raise SystemExit("[configure] host platform block not found")

path.write_text(text)
PY

    chmod +x "$configure"
}

# ---- stage: fetch -------------------------------------------------------------
do_fetch() {
	mkdir -p "$SRC"
	cd "$SRC"
	f=Python-$CPYTHON_VER.tar.xz
	d=Python-$CPYTHON_VER
	if [ ! -f "$f" ]; then
		say fetch "$f"
		fetch_tar "$f" "$PYTHON_MIRROR/$CPYTHON_VER/$f"
	elif [ ! -d "$d" ] && ! tar tf "$f" >/dev/null 2>&1; then
		say fetch "$f: not a readable tarball, refetching"
		rm -f "$f"
		fetch_tar "$f" "$PYTHON_MIRROR/$CPYTHON_VER/$f"
	fi
	if [ ! -d "$d" ]; then
		say fetch "extracting $f"
		tar xf "$f"
	fi
	sub=$d/config.sub
	if [ -f "$sub" ] && ! grep -q 'prismos\*' "$sub"; then
		sed -i 's/| serenity\* /| serenity* | prismos* /' "$sub"
	fi
	teach_configure "$SRC/$d/configure"
	say fetch "sources ready (Python-$CPYTHON_VER)"
}

# ---- stage: cc ----------------------------------------------------------------
do_cc() {
	mkdir -p "$WORK"
	cat > "$WORK/prism-cc" <<'EOF'
#!/bin/sh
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
		-I*|-D*|-U*|-g*|-O*|-f*|-W*|-m*|-pedantic*|-std*|-c|-pedantic|-pthread|-Wl,*)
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
		m|c|pthread|rt|dl|util|resolv|crypt|nsl|socket|atomic) continue ;;
		esac
		found=
		for d in $ldirs; do
			if [ -f "$d/lib$l.a" ]; then found="$d/lib$l.a"; break; fi
		done
		[ -n "$found" ] || { echo "prism-cc: cannot resolve -l$l" >&2; exit 1; }
		resolved="$resolved $found"
	done

	"$LD" -m elf_x86_64 -pie --no-dynamic-linker -z separate-code \
		-z max-page-size=4096 -z noexecstack -z norelro -z muldefs -e _start \
		-o "$out" \
		"$SYSROOT/usr/lib/Scrt1.o" "$SYSROOT/usr/lib/crti.o" \
		"$CRTBEGIN" \
		$objs \
		--start-group "$SYSROOT/usr/lib/libc.a" \
		$archives $resolved "$LIBGCC" --end-group \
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

resolve_build_python() {
	mm=$(printf '%s' "$CPYTHON_VER" | awk -F. '{print $1"."$2}')
	if [ -n "${PYTHON_FOR_BUILD:-}" ]; then
		command -v "$PYTHON_FOR_BUILD" >/dev/null 2>&1 || die "PYTHON_FOR_BUILD=$PYTHON_FOR_BUILD not found"
		echo "$PYTHON_FOR_BUILD"
		return 0
	fi
	for cand in "python$mm" python3; do
		if command -v "$cand" >/dev/null 2>&1; then
			ver=$("$cand" -c 'import sys; print(f"{sys.version_info.major}.{sys.version_info.minor}")' 2>/dev/null || true)
			if [ "$ver" = "$mm" ]; then
				echo "$cand"
				return 0
			fi
		fi
	done
	die "no host python matching $mm found; install Python $mm on host or set PYTHON_FOR_BUILD"
}

# Neutralise in the generated Makefile / pyconfig.h everything related to the
# modules disabled in Setup.local.  MUST be run *after* make has (re)generated
# the Makefile, otherwise the regeneration wipes the edits mid-build.
patch_makefile() {
	python3 - Makefile pyconfig.h <<'PY'
import re
import sys
from pathlib import Path

disabled_mods = [
    "_bz2",
    "_lzma",
    "_zstd",
    "zlib",
    "_hashlib",
    "_ssl",
    "_ctypes",
    "_sqlite3",
    "_tkinter",
    "_curses",
    "_curses_panel",
    "readline",
    "_dbm",
    "_gdbm",
]

disabled_objs = [
    "Modules/_bz2module.o",
    "Modules/_lzmamodule.o",
    "Modules/_zstdmodule.o",
    "Modules/zlibmodule.o",
    "Modules/_hashopenssl.o",
    "Modules/_ssl.o",
    "Modules/_ctypes/_ctypes.o",
    "Modules/_sqlite/connection.o",
    "Modules/_tkinter.o",
    "Modules/_cursesmodule.o",
    "Modules/_curses_panel.o",
    "Modules/readline.o",
    "Modules/_dbmmodule.o",
    "Modules/_gdbmmodule.o",
]

mk_path = Path(sys.argv[1])
mk_text = mk_path.read_text(encoding="utf-8", errors="surrogateescape")
mk_text = mk_text.replace("-DUSE_ZLIB_CRC32", "")

for obj in disabled_objs:
    mk_text = mk_text.replace(obj, "")

# Remove the .so targets of disabled modules (`Modules/_bz2.cpython-314.so: ...`)
for mod in disabled_mods:
    mk_text = re.sub(
        rf"^Modules/{re.escape(mod)}\.[^\s:]+:[^\n]*(?:\n\t[^\n]*)*",
        "",
        mk_text,
        flags=re.MULTILINE,
    )

# Safety net: drop any remaining shared-module rule (*.cpython-*.so); a fully
# static interpreter must not produce any .so at all.
mk_text = re.sub(
    r"^Modules/[^\s:]+\.cpython-[^\s:]*\.so:[^\n]*(?:\n\t[^\n]*)*",
    "",
    mk_text,
    flags=re.MULTILINE,
)

# Neutralise the object compile rules of disabled modules
for obj in disabled_objs:
    mk_text = re.sub(
        rf"^({re.escape(obj)}:[^\n]*(?:\n\t[^\n]*)*)",
        r"\1\n\t@true",
        mk_text,
        flags=re.MULTILINE,
    )

mk_path.write_text(mk_text, encoding="utf-8", errors="surrogateescape")

cfg_path = Path(sys.argv[2])
cfg_text = cfg_path.read_text(encoding="utf-8", errors="surrogateescape")
cfg_text = cfg_text.replace("#define _Py_HAVE_STRERROR_R 1", "/* #undef _Py_HAVE_STRERROR_R */")
cfg_text = cfg_text.replace("#define USE_ZLIB_CRC32 1", "/* #undef USE_ZLIB_CRC32 */")
cfg_path.write_text(cfg_text, encoding="utf-8", errors="surrogateescape")
PY
}

# ---- stage: build ---------------------------------------------------------------
do_build() {
	[ -d "$SRC/Python-$CPYTHON_VER" ] || do_fetch
	[ -x "$WORK/prism-cc" ] || do_cc
	teach_configure "$SRC/Python-$CPYTHON_VER/configure"
	build_py=$(resolve_build_python)

	rm -rf "$WORK/obj"
	mkdir -p "$WORK/obj"
	# configure asks pkg-config for zlib, uuid, bzip2, ... and takes a hit for
	# "present" without ever linking.  This is a cross build: the HOST's .pc
	# files describe libraries the target does not have (-lz, -luuid ended up
	# on the link line and prism-cc could not resolve them).  An empty
	# PKG_CONFIG_LIBDIR makes every lookup miss, so configure falls back to
	# its header checks against the PrismOS sysroot.
	mkdir -p "$WORK/no-pkgconfig"
	cd "$WORK/obj"

	say build "configure --host=x86_64-prismos (build python: $build_py)"
	MODULE_BUILDTYPE=static \
	PKG_CONFIG_PATH= \
	PKG_CONFIG_LIBDIR="$WORK/no-pkgconfig" \
	ac_cv_file__dev_ptmx=no \
	ac_cv_file__dev_ptc=no \
	ac_cv_have_long_long_align=yes \
	ac_cv_buggy_getaddrinfo=no \
	CC="$WORK/prism-cc" \
	CC_FOR_BUILD="${CC_FOR_BUILD:-cc -std=gnu17}" \
	AR="$PREFIX/bin/x86_64-prismos-ar" \
	RANLIB="$PREFIX/bin/x86_64-prismos-ranlib" \
	READELF="$PREFIX/bin/x86_64-prismos-readelf" \
	sh "$SRC/Python-$CPYTHON_VER/configure" \
		--build="$(sh "$REPO/usr/ports/toolchain/guess.sh" "$SRC/Python-$CPYTHON_VER/config.guess")" \
		--host=x86_64-prismos \
		--prefix=/usr \
		--with-build-python="$build_py" \
		--disable-shared \
		--without-ensurepip \
		--without-pymalloc \
		--without-doc-strings \
		--disable-test-modules \
		> "$WORK/configure.log" 2>&1 \
		|| { tail -35 "$WORK/configure.log"; die "configure failed (see $WORK/configure.log)"; }

	cat > Modules/Setup.local <<'EOF'
*disabled*
_bz2
_lzma
_zstd
zlib
_hashlib
_ssl
_ctypes
_sqlite3
_tkinter
_curses
_curses_panel
readline
_dbm
_gdbm
_uuid

*static*
EOF

	# Every stdlib extension is linked into the interpreter (a static PIE has
	# no libpython for a .so to bind to).  --disable-shared does NOT do that:
	# configure picks the module build type with
	# MODULE_BUILDTYPE=${MODULE_BUILDTYPE:-shared}, hence the variable passed
	# to configure above (it writes `*static*` in the generated
	# Modules/Setup.stdlib).  --disable-test-modules removes the only modules
	# that must stay shared (_testmultiphase, xxlimited, ...).  With both,
	# MODSHARED_NAMES in the Makefile is empty and no module is linked as .so.
	grep -q '^\*static\*' Modules/Setup.stdlib \
		|| die "Modules/Setup.stdlib has no *static* section: MODULE_BUILDTYPE was not honoured"

	# Let make regenerate the Makefile from Makefile.pre + Setup.local BEFORE
	# patching, otherwise the regeneration (triggered by Setup.local being
	# newer than the Makefile) wipes the patch mid-build and the disabled
	# modules come back as -shared rules -> "prism-cc: nothing to link".
	say build "make Makefile (regeneration)"
	make Makefile > "$WORK/build.log" 2>&1 || true

	patch_makefile

	say build "make -j$JOBS"
	make -j"$JOBS" > "$WORK/build.log" 2>&1 \
		|| { tail -45 "$WORK/build.log"; die "make failed (see $WORK/build.log)"; }
	# CPython can regenerate the Makefile DURING the build (after the
	# generate-posix-vars step), which wipes the patch mid-run. So: after every
	# make pass (success or failure), re-apply the patch if the log shows a
	# regeneration, and re-run. Already-built objects are reused, so this
	# converges in a pass or two.
	pass=1
	ok=
	while [ "$pass" -le 4 ]; do
		say build "make -j$JOBS (pass $pass)"
		: > "$WORK/build.log"
		if make -j"$JOBS" > "$WORK/build.log" 2>&1; then
			ok=1
		fi
		if grep -q "The Makefile was updated, you may need to re-run make\." "$WORK/build.log"; then
			patch_makefile
			pass=$((pass + 1))
			continue
		fi
		if [ -n "$ok" ]; then break; fi
		tail -45 "$WORK/build.log"
		die "make failed (see $WORK/build.log)"
	done
	[ -n "$ok" ] || die "make did not converge after Makefile regenerations"

	[ -f python ] || die "obj/python missing"
	say build "$WORK/obj/python ($(du -h python | cut -f1) unstripped)"
}

# ---- stage: stage ---------------------------------------------------------------
do_stage() {
	[ -f "$WORK/obj/python" ] || do_build
	mkdir -p "$OUT"
	say stage "stripping python -> $OUT/python3"
	"$PREFIX/bin/x86_64-prismos-strip" --strip-all -o "$OUT/python3" "$WORK/obj/python"
	size=$(wc -c < "$OUT/python3")
	[ "$size" -le "$MAX_STAGED" ] \
		|| die "$OUT/python3 is $size bytes, over MAX_STAGED ($MAX_STAGED)"

	# The stdlib: prefix=/usr, so python3 looks in /usr/lib/python3.MINOR.
	mm=$(printf '%s' "$CPYTHON_VER" | awk -F. '{print $1"."$2}')
	LIBDST=$OUT/usr/lib/python$mm
	rm -rf "$OUT/usr"
	mkdir -p "$LIBDST"
	cp -a "$SRC/Python-$CPYTHON_VER/Lib/." "$LIBDST/"
	# modules disabled in Setup.local + things useless on the target
	( cd "$LIBDST" && rm -rf test tests idlelib tkinter turtledemo turtle.py \
		ensurepip lib2to3 pydoc_data site-packages/* \
		sqlite3 dbm curses )
	# getpath uses lib-dynload as its exec_prefix landmark (empty: static build)
	mkdir -p "$LIBDST/lib-dynload"
	: > "$LIBDST/lib-dynload/.keep"
	find "$LIBDST" -name __pycache__ -type d -prune -exec rm -rf {} +
	find "$LIBDST" -type d -name 'test*' -prune -exec rm -rf {} +
	# build-time generated sysconfig data
	cp "$WORK"/obj/build/lib.*/_sysconfigdata_*.py "$LIBDST/" 2>/dev/null \
		|| cp "$WORK"/obj/_sysconfigdata_*.py "$LIBDST/" 2>/dev/null || true
	say stage "stdlib -> $LIBDST ($(du -sh "$LIBDST" | cut -f1))"
	say stage "$OUT/python3 ($(du -h "$OUT/python3" | cut -f1))"
}

# ---- stage: verify --------------------------------------------------------------
do_verify() {
	[ -f "$OUT/python3" ] || do_stage
	say verify "loader contract via verify.sh"
	sh "$REPO/usr/ports/toolchain/verify.sh" "$WORK/obj/python" "$SYSROOT" custom || true

	RE=$PREFIX/bin/x86_64-prismos-readelf
	needed=$($RE -dW "$OUT/python3" | grep -c '(NEEDED)' || true)
	[ "$needed" = 0 ] || die "stripped python3 has DT_NEEDED entries"
	interp=$($RE -lW "$OUT/python3" | grep -c INTERP || true)
	[ "$interp" = 0 ] || die "stripped python3 has a PT_INTERP"
	size=$(wc -c < "$OUT/python3")
	[ "$size" -le "$MAX_STAGED" ] || die "stripped python3 is over MAX_STAGED ($MAX_STAGED)"

	say verify "smoke test skipped (prism_emu lacks getrandom/futex): test live in QEMU"
}

case "$STAGE" in
	all)     do_fetch; do_cc; do_build; do_stage; do_verify ;;
	fetch)   do_fetch ;;
	cc)      do_cc ;;
	build)   do_build ;;
	stage)   do_stage ;;
	verify)  do_verify ;;
	*) echo "unknown stage: $STAGE (try: list)" >&2; exit 2 ;;
esac