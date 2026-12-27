#!/bin/sh
set -eu

REPO=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
PREFIX=${PREFIX:-$REPO/build/toolchain/usr}
SYSROOT=$PREFIX/x86_64-prismos
SRC=${SRC:-$REPO/build/ncurses-src}
WORK=$REPO/build/ncurses-native
OUT=$REPO/build/ncurses-out
XORG_SYSROOT=$REPO/build/xorg-native/sysroot
NANO_OUT=$REPO/build/nano-out
JOBS=${JOBS:-$(nproc 2>/dev/null || echo 2)}
[ "$JOBS" -gt 8 ] && JOBS=8
NCURSES_VER=${NCURSES_VER:-6.6}
GNU=${GNU:-https://mirrors.kernel.org/gnu}
TERMINFO_FILE=p/prism
STAGE=all

while [ $# -gt 0 ]; do
    case "$1" in
        --prefix) PREFIX=$2; SYSROOT=$2/x86_64-prismos; shift 2 ;;
        --src)    SRC=$2; shift 2 ;;
        --jobs)   JOBS=$2; shift 2 ;;
        stage)    STAGE=$2; shift 2 ;;
        list)     echo "fetch cc curses tic stage"; exit 0 ;;
        *) echo "usage: $0 [--prefix dir] [--src dir] [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
    esac
done

PATCHES=$REPO/usr/ports/ncurses/patches
say() { printf '[ncurses/%s] %s\n' "$1" "$2"; }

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
    echo "ports/ncurses: $f: download failed or not a tarball" >&2
    exit 1
}

[ -x "$PREFIX/bin/x86_64-prismos-gcc" ] || {
    echo "ports/ncurses: no toolchain in $PREFIX -- run make mlibc first" >&2
    exit 1
}
[ -f "$SYSROOT/usr/lib/libc.a" ] || {
    echo "ports/ncurses: no libc.a in sysroot -- run make mlibc first" >&2
    exit 1
}
# On PrismOS the tic this port builds; elsewhere the host's, a PrismOS program
# would not run.
if [ "$(uname -s)" = PrismOS ]; then
    TIC=$OUT/tic
else
    TIC=tic
    command -v tic >/dev/null || {
        echo "ports/ncurses: no host tic -- install ncurses-bin" >&2
        exit 1
    }
fi

do_fetch() {
    mkdir -p "$SRC"
    cd "$SRC"
    f="ncurses-$NCURSES_VER.tar.gz"
    d="ncurses-$NCURSES_VER"
    if [ ! -f "$f" ]; then
        say fetch "$f"
        fetch_tar "$f" "$GNU/ncurses/$f" "https://ftp.gnu.org/gnu/ncurses/$f"
    fi
    if [ ! -d "$d" ]; then
        say fetch "extracting $f"
        tar xzf "$f"
    fi
    if [ -f "$PATCHES/$d-prismos.patch" ]; then
        if patch -d "$d" -p1 -N --no-backup-if-mismatch < "$PATCHES/$d-prismos.patch" >/dev/null 2>&1; then
            say fetch "$d: prismos triplet patch applied"
        else
            say fetch "$d: prismos triplet patch already in place"
        fi
    fi
    conf="$SRC/$d/configure"
    if grep -q '(linux\*|gnu\*|k\*bsd\*-gnu|freebsd\*)' "$conf"; then
        sed -i 's/(linux\*|gnu\*|k\*bsd\*-gnu|freebsd\*)/(linux*|gnu*|k*bsd*-gnu|freebsd*|*prismos*)/' "$conf"
    fi
    if grep -q '(linux\*|gnu\*|k\*bsd\*-gnu)' "$conf"; then
        sed -i 's/(linux\*|gnu\*|k\*bsd\*-gnu)/(linux*|gnu*|k*bsd*-gnu|*prismos*)/' "$conf"
    fi
    grep -q '\*prismos\*' "$conf" || {
        echo "ports/ncurses: configure was not taught prismos triplet" >&2
        exit 1
    }
}

do_cc() {
    mkdir -p "$WORK"
    cat > "$WORK/prism-cc" <<'EOF'
#!/bin/sh
set -e
REPO=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
PREFIX=$REPO/build/toolchain/usr
SYSROOT=$PREFIX/x86_64-prismos
PORTSYS=
PORTSYS_DIR=$(dirname "$0")/sysroot
if [ -d "$PORTSYS_DIR" ]; then
    PORTSYS=$(cd "$PORTSYS_DIR" && pwd)
fi
CCRAW=$PREFIX/bin/x86_64-prismos-gcc
LD=$PREFIX/bin/x86_64-prismos-ld
LIBGCC=$($CCRAW -print-libgcc-file-name)
GCCINC=$($CCRAW -print-file-name=include)
BASE="-O2 -ffreestanding -fPIE -fno-stack-protector -fno-asynchronous-unwind-tables -fno-math-errno"
LIBCSO=$SYSROOT/usr/lib/libc.so

compile() {
    exec "$CCRAW" $BASE -nostdinc -isystem "$GCCINC" -isystem "$SYSROOT/usr/include" "$@"
}

link() {
    out= objs= archives= libs= ldirs= srcs= tmpobjs= wflags= ldflags= xflags=
    mode=${PRISM_LINK_MODE:-static}
    while [ $# -gt 0 ]; do
        case "$1" in
            -o) out=$2; shift 2 ;;
            --version|-v|-V|-qversion|-dumpversion|-dumpmachine|-print-*) exec "$CCRAW" "$@" ;;
            -shared) mode=dso; shift ;;
            -Wl,*)
                oifs=$IFS; IFS=,
                for w in ${1#-Wl,}; do
                    [ "$w" = -stats ] && continue
                    wflags="$wflags $w"
                done
                IFS=$oifs; shift ;;
            -I*|-D*|-U*) xflags="$xflags $1"; shift ;;
            -g*|-O*|-f*|-W*|-m*|-pedantic*|-std*|-c|-pedantic) shift ;;
            -L) ldirs="$ldirs $2"; shift 2 ;;
            -L*) ldirs="$ldirs ${1#-L}"; shift ;;
            -l) libs="$libs $2"; shift 2 ;;
            -l*) libs="$libs ${1#-l}"; shift ;;
            *.lo) objs="$objs ${1%.lo}.o"; shift ;;
            *.o) objs="$objs $1"; shift ;;
            *.a) archives="$archives $1"; shift ;;
            *.c) srcs="$srcs $1"; shift ;;
            *) shift ;;
        esac
    done
    soname= prev= prevkind=
    for w in $wflags; do
        if [ -n "$prev" ]; then
            case $prevkind in
                soname) soname=$w ;;
                l) libs="$libs $w" ;;
            esac
            prev=; prevkind=; continue
        fi
        case $w in
            -soname) prev=$w; prevkind=soname ;;
            -l) prev=$w; prevkind=l ;;
            -l*) libs="$libs ${w#-l}" ;;
            -L*) ldirs="$ldirs ${w#-L}" ;;
            *) ldflags="$ldflags $w" ;;
        esac
    done
    [ -n "$out" ] || out=a.out
    for f in $srcs; do
        o=$(mktemp "$(dirname "$0")/prism-cc.XXXXXX")
        if ! "$CCRAW" $BASE -nostdinc -isystem "$GCCINC" -isystem "$SYSROOT/usr/include" $xflags -c "$f" -o "$o"; then
            rm -f "$o"; exit 1
        fi
        objs="$objs $o"; tmpobjs="$tmpobjs $o"
    done
    resolve() {
        l=$1
        if [ "$mode" != static ]; then
            for d in "$PORTSYS" $ldirs "$SYSROOT/usr/lib"; do
                if [ -n "$d" ] && [ -f "$d/lib$l.so" ]; then
                    echo "$d/lib$l.so"; return
                fi
                for s in "$d/lib$l".so.*; do
                    if [ -f "$s" ]; then echo "$s"; return; fi
                done
            done
            [ "$mode" = dso ] && return
        fi
        for d in $ldirs "$SYSROOT/usr/lib"; do
            if [ -f "$d/lib$l.a" ]; then echo "$d/lib$l.a"; return; fi
        done
    }
    resolved=
    for l in $libs; do
        found=$(resolve "$l")
        [ -n "$found" ] || { rm -f $tmpobjs; echo "prism-cc: cannot resolve -l$l" >&2; exit 1; }
        resolved="$resolved $found"
    done
    if [ "$mode" = dso ]; then
        [ -n "$soname" ] || soname=${out##*/}
        "$LD" -m elf_x86_64 -shared -z max-page-size=4096 -z separate-code -z noexecstack -z norelro \
            -soname "$soname" -o "$out" $objs $archives $resolved "$LIBGCC" $ldflags
        rc=$?; rm -f $tmpobjs; exit $rc
    fi
    "$LD" -m elf_x86_64 -pie --no-dynamic-linker -z separate-code -z max-page-size=4096 -z noexecstack -z norelro -e _start \
        -o "$out" "$SYSROOT/usr/lib/Scrt1.o" "$SYSROOT/usr/lib/crti.o" \
        "$("$CCRAW" -print-file-name=crtbeginS.o)" $objs \
        --start-group "$SYSROOT/usr/lib/libc.a" $archives $resolved "$LIBGCC" --end-group \
        "$("$CCRAW" -print-file-name=crtendS.o)" "$SYSROOT/usr/lib/crtn.o" $ldflags
    rc=$?; rm -f $tmpobjs; exit $rc
}

case " $* " in
    *" -E "*|*" -M"*|*" -c "*) compile "$@" ;;
    *) link "$@" ;;
esac
EOF
    chmod +x "$WORK/prism-cc"
}

do_curses() {
    [ -d "$SRC/ncurses-$NCURSES_VER" ] || do_fetch
    [ -x "$WORK/prism-cc" ] || do_cc
    rm -rf "$WORK/ncurses-obj"
    mkdir -p "$WORK/ncurses-obj"
    cd "$WORK/ncurses-obj"
    BUILD=$(sh "$REPO/usr/ports/toolchain/guess.sh" "$SRC/ncurses-$NCURSES_VER/config.guess")
    BUILD_CC=$(command -v cc || command -v clang)
    say curses "configure --host=x86_64-prismos"
    env CC="$WORK/prism-cc" \
        AR="$PREFIX/bin/x86_64-prismos-ar" \
        RANLIB="$PREFIX/bin/x86_64-prismos-ranlib" \
        STRIP="$PREFIX/bin/x86_64-prismos-strip" \
        CFLAGS="-O2 -D_GNU_SOURCE -fPIC" \
        LDFLAGS="" \
        "$SRC/ncurses-$NCURSES_VER/configure" \
            --build="$BUILD" \
            --host=x86_64-prismos \
            --prefix=/usr \
            --enable-widec \
            --without-cxx --without-cxx-binding \
            --without-progs --without-tack --without-tests \
            --without-manpages \
            --with-shared --with-normal \
            --without-gpm --without-dlsym \
            --disable-db-install \
            --with-terminfo-dirs=/usr/share/terminfo \
            --with-default-terminfo-dir=/usr/share/terminfo \
            --with-build-cc="$BUILD_CC" --with-build-cflags="-O2" \
            > "$WORK/ncurses-configure.log" 2>&1 || { tail -30 "$WORK/ncurses-configure.log"; exit 1; }
    say curses "make -j$JOBS"
    make -j"$JOBS" > "$WORK/ncurses-build.log" 2>&1 || { tail -40 "$WORK/ncurses-build.log"; exit 1; }
    make -j1 install.libs DESTDIR="$WORK/sysroot" > "$WORK/ncurses-install.log" 2>&1 || { tail -20 "$WORK/ncurses-install.log"; exit 1; }
}

# tic alone of ncurses's programs, linked with the static library: PrismOS
# compiles its terminfo entries and bash's termcap with it.
do_tic() {
    src=$SRC/ncurses-$NCURSES_VER
    obj=$WORK/ncurses-obj
    rm -rf "$WORK/tic"
    mkdir -p "$WORK/tic"
    cd "$WORK/tic"
    say tic "tic"
    # what progs/Makefile generates
    sh "$src/progs/MKtermsort.sh" awk "$src/include/Caps" > termsort.h
    cat > transform.h <<'EOF'
#ifndef __TRANSFORM_H
#define __TRANSFORM_H 1
#include <progs.priv.h>
extern bool same_program(const char *, const char *);
#define PROG_CAPTOINFO "captoinfo"
#define PROG_INFOTOCAP "infotocap"
#define PROG_CLEAR "clear"
#define PROG_RESET "reset"
#define PROG_INIT "init"
#endif
EOF
    # and the half of ncurses that writes entries, which the library leaves out
    # when no program asks for it (--without-progs)
    objs=
    for f in progs/tic progs/dump_entry progs/tparm_type progs/transform \
        ncurses/tinfo/alloc_entry ncurses/tinfo/captoinfo ncurses/tinfo/comp_expand \
        ncurses/tinfo/comp_parse ncurses/tinfo/comp_scan ncurses/tinfo/parse_entry \
        ncurses/tinfo/write_entry; do
        "$WORK/prism-cc" -O2 -D_GNU_SOURCE -DHAVE_CONFIG_H -DNCURSES_STATIC -DACTUAL_TIC='"tic"' \
            -I. -I"$src/progs" -I"$obj/ncurses" -I"$src/ncurses" -I"$obj/include" -I"$src/include" \
            -c "$src/$f.c" -o "${f##*/}.o"
        objs="$objs ${f##*/}.o"
    done
    # shellcheck disable=SC2086
    "$WORK/prism-cc" -o tic $objs "$obj/lib/libncursesw.a"
}

do_stage() {
    dsoinst=$(ls "$WORK"/sysroot/usr/lib/libncursesw.so.* 2>/dev/null | head -1)
    [ -f "$dsoinst" ] || { echo "ports/ncurses: DSO missing" >&2; exit 1; }
    major=$(echo "$NCURSES_VER" | cut -d. -f1)
    soname=$($PREFIX/bin/x86_64-prismos-readelf -dW "$dsoinst" | sed -n 's/.*SONAME.*\[\(.*\)\]/\1/p')
    [ "$soname" = "libncursesw.so.$major" ] || {
        echo "ports/ncurses: bad SONAME '$soname'" >&2; exit 1
    }

    rm -rf "$OUT"
    mkdir -p "$OUT/usr/include" "$OUT/usr/lib" "$OUT/terminfo/p"
    cp -a "$WORK/sysroot/usr/include/." "$OUT/usr/include/"
    cp -a "$WORK/sysroot/usr/lib/." "$OUT/usr/lib/"
    cp -f "$dsoinst" "$OUT/libncursesw.so.$major"
    "$PREFIX/bin/x86_64-prismos-strip" --strip-unneeded "$OUT/libncursesw.so.$major" 2>/dev/null || true

    "$PREFIX/bin/x86_64-prismos-strip" --strip-all -o "$OUT/tic" "$WORK/tic/tic"

    src_info=$REPO/usr/ports/ncurses/prism.src
    [ -f "$src_info" ] || src_info=$REPO/usr/ports/nano/prism.src
    "$TIC" -x -o "$OUT/terminfo" "$src_info"

    mkdir -p "$XORG_SYSROOT/usr/include" "$XORG_SYSROOT/usr/lib"

    mkdir -p "$XORG_SYSROOT/usr/include" "$XORG_SYSROOT/usr/lib"

    cp -a "$OUT/usr/include/." "$XORG_SYSROOT/usr/include/"
    cp -a "$OUT/usr/lib/." "$XORG_SYSROOT/usr/lib/"

    # Install the actual shared library
    install -m 755 "$OUT/libncursesw.so.$major" \
        "$XORG_SYSROOT/usr/lib/libncursesw.so.$major"

    # Create linker symlink
    ln -sfn "libncursesw.so.$major" \
        "$XORG_SYSROOT/usr/lib/libncursesw.so"

    # Verify both library and symlink
    [ -f "$XORG_SYSROOT/usr/lib/libncursesw.so.$major" ] || {
        echo "ports/ncurses: versioned DSO missing from XORG_SYSROOT" >&2
        exit 1
    }

    [ -e "$XORG_SYSROOT/usr/lib/libncursesw.so" ] || {
        echo "ports/ncurses: linker symlink is broken" >&2
        exit 1
    }

    mkdir -p "$NANO_OUT/terminfo/p"
    cp -f "$OUT/libncursesw.so.$major" "$NANO_OUT/libncursesw.so.$major"
    cp -f "$OUT/terminfo/$TERMINFO_FILE" "$NANO_OUT/terminfo/p/prism"
    say stage "installed ncurses $NCURSES_VER into $OUT, $XORG_SYSROOT and $NANO_OUT"
}

case "$STAGE" in
    all)    do_fetch; do_cc; do_curses; do_tic; do_stage ;;
    fetch)  do_fetch ;;
    cc)     do_cc ;;
    curses) do_curses ;;
    tic)    do_tic ;;
    stage)  do_stage ;;
    *) echo "unknown stage: $STAGE" >&2; exit 2 ;;
esac