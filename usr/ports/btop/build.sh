#!/bin/sh
set -e

REPO=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
PREFIX=${PREFIX:-$REPO/build/toolchain/usr}
SYSROOT=$PREFIX/x86_64-prismos
SRC=${SRC:-$REPO/build/btop-src}
WORK=${WORK:-$REPO/build/btop-native}
OUT=${OUT:-$REPO/build/btop-out}
JOBS=${JOBS:-$(nproc 2>/dev/null || echo 2)}
[ "$JOBS" -gt 8 ] && JOBS=8
BTOP_VER=${BTOP_VER:-1.4.8}
STAGE=all

while [ $# -gt 0 ]; do
    case "$1" in
        --prefix) PREFIX=$2; SYSROOT=$2/x86_64-prismos; shift 2 ;;
        --src)    SRC=$2; shift 2 ;;
        --jobs)   JOBS=$2; shift 2 ;;
        stage)    STAGE=$2; shift 2 ;;
        list)     echo "fetch build stage verify"; exit 0 ;;
        *) echo "usage: $0 [--prefix dir] [--src dir] [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
    esac
done

PATCHES=$REPO/usr/ports/btop/patches
D="btop-$BTOP_VER"
say() { printf '[btop/%s] %s\n' "$1" "$2"; }

fetch_tar() {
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
    echo "ports/btop: $f: download failed or not a tarball" >&2
    exit 1
}

[ -x "$PREFIX/bin/x86_64-prismos-g++" ] || {
    echo "ports/btop: no C++ cross compiler in $PREFIX -- run make mlibc first" >&2
    exit 1
}
[ -f "$SYSROOT/usr/lib/libc.so" ] || {
    echo "ports/btop: no libc.so in sysroot -- run make mlibc first" >&2
    exit 1
}

do_fetch() {
    mkdir -p "$SRC"
    cd "$SRC"
    f="v$BTOP_VER.tar.gz"
    if [ ! -f "$f" ]; then
        say fetch "$f"
        fetch_tar "$f" \
            "https://github.com/aristocratos/btop/archive/refs/tags/v$BTOP_VER.tar.gz"
    fi
    # always from the archive: a tree patched earlier would refuse, silently,
    # a patch that has changed since
    say fetch "extracting $f"
    rm -rf "${D:?}"
    tar xf "$f"
    patch -s -d "$D" -p1 --no-backup-if-mismatch < "$PATCHES/$D-prismos.patch" || {
        echo "ports/btop: $D-prismos.patch does not apply" >&2
        exit 1
    }
}

do_build() {
    [ -d "$SRC/$D" ] || do_fetch
    rm -rf "$WORK"
    mkdir -p "$WORK/obj"
    SRCROOT="$SRC/$D"
    OBJ="$WORK/obj"
    sed -e 's|@GIT_COMMIT@|prismos|' \
        -e 's|@CONFIGURE_COMMAND@||' \
        -e 's|@COMPILER@|g++|' \
        -e 's|@COMPILER_VERSION@|14.2.0|' \
        "$SRCROOT/src/config.h.in" > "$OBJ/config.h"

    CXX="$PREFIX/bin/x86_64-prismos-g++"
    CXXFLAGS="-std=c++23 -fPIE -pthread -DFMT_HEADER_ONLY -D_GLIBCXX_ASSERTIONS -D_FILE_OFFSET_BITS=64 -O2 -isystem $SRCROOT/include -I$SRCROOT/src -I$OBJ"
    say build "compiling btop $BTOP_VER"
    objs=
    for f in "$SRCROOT"/src/*.cpp "$SRCROOT"/src/linux/*.cpp; do
        o="$OBJ/$(basename "${f%.cpp}").o"
        # shellcheck disable=SC2086
        $CXX $CXXFLAGS -c "$f" -o "$o" || { echo "ports/btop: failed to compile $f" >&2; exit 1; }
        objs="$objs $o"
    done

    CC="$PREFIX/bin/x86_64-prismos-gcc"
    LD="$PREFIX/bin/x86_64-prismos-ld"
    CRT=$($CC -print-file-name=crtbeginS.o)
    CRTEND=$($CC -print-file-name=crtendS.o)
    LIBGCC=$($CC -print-libgcc-file-name)
    say build "linking dynamic PIE (libstdc++.so.6, libm.so, libgcc_s.so.1, libc.so)"
    # shellcheck disable=SC2086
    "$LD" -m elf_x86_64 -pie --dynamic-linker /lib/ld.so -z now \
        -z separate-code -z max-page-size=4096 -z noexecstack -z norelro \
        -e _start -o "$WORK/btop" \
        "$SYSROOT/usr/lib/Scrt1.o" "$SYSROOT/usr/lib/crti.o" "$CRT" $objs \
        -L"$SYSROOT/lib" -L"$SYSROOT/usr/lib" \
        -rpath-link "$SYSROOT/lib" -rpath-link "$SYSROOT/usr/lib" \
        -lstdc++ -lm -lgcc_s "$LIBGCC" -lc -lgcc_s "$LIBGCC" \
        "$CRTEND" "$SYSROOT/usr/lib/crtn.o"

    [ -x "$WORK/btop" ] || { echo "ports/btop: btop binary missing" >&2; exit 1; }
    needed=$($PREFIX/bin/x86_64-prismos-readelf -dW "$WORK/btop" \
        | grep '(NEEDED)' | sed 's/.*\[\(.*\)\]/\1/' | tr '\n' ' ')
    for lib in libstdc++.so.6 libm.so libgcc_s.so.1 libc.so; do
        case " $needed " in
            *" $lib "*) ;;
            *) echo "ports/btop: missing DT_NEEDED $lib in [$needed]" >&2; exit 1 ;;
        esac
    done
    say btop "dyn: DT_NEEDED $(echo $needed | tr -s ' ')"
}

do_stage() {
    mkdir -p "$OUT"
    cp -f "$WORK/btop" "$OUT/btop"
    "$PREFIX/bin/x86_64-prismos-strip" --strip-all "$OUT/btop" 2>/dev/null || true
    say stage "staged btop into $OUT"
}

do_verify() {
    [ -x "$OUT/btop" ] || { echo "ports/btop: $OUT/btop missing" >&2; exit 1; }
    say verify "ok"
}

# Two makes at once would delete each other's objects: the second one waits.
if command -v flock >/dev/null; then
    exec 9> "$REPO/build/btop.lock"
    flock 9
fi

case "$STAGE" in
    all)    do_fetch; do_build; do_stage; do_verify ;;
    fetch)  do_fetch ;;
    build)  do_build ;;
    stage)  do_stage ;;
    verify) do_verify ;;
    *) echo "unknown stage: $STAGE" >&2; exit 2 ;;
esac
