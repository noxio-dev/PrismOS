#!/bin/sh
set -e

REPO=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
PREFIX=$REPO/build/toolchain/usr
SYSROOT=$PREFIX/x86_64-prismos
NCURSES_SYSROOT=${NCURSES_SYSROOT:-$REPO/build/ncurses-native/sysroot}
NCURSES_OUT=${NCURSES_OUT:-$REPO/build/ncurses-out}
SRC=$REPO/build/nano-src
WORK=$REPO/build/nano-native
OUT=$REPO/build/nano-out
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8
NANO_VER=${NANO_VER:-9.3}
GNU=${GNU:-https://mirrors.kernel.org/gnu}
STAGE=all

while [ $# -gt 0 ]; do
    case "$1" in
        --prefix) PREFIX=$2; SYSROOT=$2/x86_64-prismos; shift 2 ;;
        --src)    SRC=$2; shift 2 ;;
        --jobs)   JOBS=$2; shift 2 ;;
        stage)    STAGE=$2; shift 2 ;;
        list)     echo "fetch cc nano stage verify"; exit 0 ;;
        *) echo "usage: $0 [--prefix dir] [--src dir] [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
    esac
done

PATCHES=$REPO/usr/ports/nano/patches
say() { printf '[nano/%s] %s\n' "$1" "$2"; }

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
    echo "ports/nano: $f: download failed or not a tarball" >&2
    exit 1
}

[ -x "$PREFIX/bin/x86_64-prismos-gcc" ] || {
    echo "ports/nano: no toolchain in $PREFIX -- run make mlibc first" >&2
    exit 1
}
[ -f "$SYSROOT/usr/lib/libc.a" ] || {
    echo "ports/nano: no libc.a in sysroot -- run make mlibc first" >&2
    exit 1
}

do_fetch() {
    mkdir -p "$SRC"
    cd "$SRC"
    f="nano-$NANO_VER.tar.xz"
    d="nano-$NANO_VER"
    if [ ! -f "$f" ]; then
        say fetch "$f"
        fetch_tar "$f" "$GNU/nano/$f" "https://ftp.gnu.org/gnu/nano/$f"
    fi
    if [ ! -d "$d" ]; then
        say fetch "extracting $f"
        tar xf "$f"
    fi
    if [ -f "$PATCHES/$d-prismos.patch" ]; then
        if patch -d "$d" -p1 -N --no-backup-if-mismatch < "$PATCHES/$d-prismos.patch" >/dev/null 2>&1; then
            say fetch "$d: prismos triplet patch applied"
        else
            say fetch "$d: prismos triplet patch already in place"
        fi
    fi
}

do_cc() {
    mkdir -p "$WORK"
    cat > "$WORK/prism-cc" <<'EOF'
#!/bin/sh
set -e
REPO=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
PREFIX=$REPO/build/toolchain/usr
SYSROOT=$PREFIX/x86_64-prismos
PORTSYS=${NCURSES_SYSROOT:-$REPO/build/ncurses-native/sysroot}/usr/lib
[ -d "$PORTSYS" ] || PORTSYS=
CCRAW=$PREFIX/bin/x86_64-prismos-gcc
LD=$PREFIX/bin/x86_64-prismos-ld
CRTBEGIN=$($CCRAW -print-file-name=crtbeginS.o)
CRTEND=$($CCRAW -print-file-name=crtendS.o)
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
                if [ -n "$d" ] && [ -f "$d/lib$l.so" ]; then echo "$d/lib$l.so"; return; fi
                for s in "$d/lib$l".so.*; do
                    if [ -f "$s" ]; then echo "$s"; return; fi
                done
            done
            [ "$mode" = dso ] && return
        fi
        for d in "$PORTSYS" $ldirs "$SYSROOT/usr/lib"; do
            if [ -n "$d" ] && [ -f "$d/lib$l.a" ]; then echo "$d/lib$l.a"; return; fi
        done
    }
    resolved=
    for l in $libs; do
        found=$(resolve "$l")
        [ -n "$found" ] || { rm -f $tmpobjs; echo "prism-cc: cannot resolve -l$l" >&2; exit 1; }
        resolved="$resolved $found"
    done
    if [ "$mode" = dyn ]; then
        case " $resolved " in
            *" $LIBCSO "*) ;;
            *) resolved="$resolved $LIBCSO" ;;
        esac
        rplinks=
        [ -n "$PORTSYS" ] && rplinks="-rpath-link $PORTSYS"
        "$LD" -m elf_x86_64 -pie --dynamic-linker /lib/ld.so -z now -z separate-code \
            -z max-page-size=4096 -z noexecstack -z norelro -e _start -o "$out" \
            "$SYSROOT/usr/lib/Scrt1.o" "$SYSROOT/usr/lib/crti.o" "$CRTBEGIN" $objs \
            --start-group $resolved $archives "$LIBGCC" --end-group \
            "$CRTEND" "$SYSROOT/usr/lib/crtn.o" $rplinks -rpath-link "$SYSROOT/usr/lib" $ldflags
        rc=$?; rm -f $tmpobjs; exit $rc
    fi
    "$LD" -m elf_x86_64 -pie --no-dynamic-linker -z separate-code -z max-page-size=4096 -z noexecstack -z norelro -e _start \
        -o "$out" "$SYSROOT/usr/lib/Scrt1.o" "$SYSROOT/usr/lib/crti.o" "$CRTBEGIN" $objs \
        --start-group "$SYSROOT/usr/lib/libc.a" $archives $resolved "$LIBGCC" --end-group \
        "$CRTEND" "$SYSROOT/usr/lib/crtn.o" $ldflags
    rc=$?; rm -f $tmpobjs; exit $rc
}

case " $* " in
    *" -E "*|*" -M"*|*" -c "*) compile "$@" ;;
    *) link "$@" ;;
esac
EOF
    chmod +x "$WORK/prism-cc"
}

do_nano() {
    [ -f "$NCURSES_SYSROOT/usr/lib/libncursesw.a" ] || {
        echo "ports/nano: missing ncurses in $NCURSES_SYSROOT -- run make ncurses first" >&2
        exit 1
    }
    [ -d "$SRC/nano-$NANO_VER" ] || do_fetch
    [ -x "$WORK/prism-cc" ] || do_cc
    for build in nano-obj-static nano-obj; do
        case $build in
            nano-obj-static) mode=static ;;
            nano-obj)        mode=dyn ;;
        esac
        rm -rf "$WORK/$build"
        mkdir -p "$WORK/$build"
        cd "$WORK/$build"
        BUILD=$(sh "$REPO/usr/ports/toolchain/guess.sh" "$SRC/nano-$NANO_VER/config.guess")
        env PRISM_LINK_MODE="$mode" \
            NCURSES_SYSROOT="$NCURSES_SYSROOT" \
            CC="$WORK/prism-cc" \
            AR="$PREFIX/bin/x86_64-prismos-ar" \
            RANLIB="$PREFIX/bin/x86_64-prismos-ranlib" \
            STRIP="$PREFIX/bin/x86_64-prismos-strip" \
            PKG_CONFIG=false \
            CFLAGS="-O2 -I$NCURSES_SYSROOT/usr/include" \
            LDFLAGS="-L$NCURSES_SYSROOT/usr/lib" \
            LIBS="-lncursesw" \
            "$SRC/nano-$NANO_VER/configure" \
                --build="$BUILD" \
                --host=x86_64-prismos \
                --prefix=/usr \
                --disable-nls --disable-rpath \
                --disable-speller --disable-libmagic \
                > "$WORK/$build-configure.log" 2>&1 || { tail -30 "$WORK/$build-configure.log"; exit 1; }
        PRISM_LINK_MODE="$mode" NCURSES_SYSROOT="$NCURSES_SYSROOT" \
            make -j"$JOBS" > "$WORK/$build-build.log" 2>&1 || { tail -40 "$WORK/$build-build.log"; exit 1; }
        [ -f "src/nano" ] || { echo "ports/nano: $build/src/nano missing" >&2; exit 1; }
    done
    needed=$($PREFIX/bin/x86_64-prismos-readelf -dW "$WORK/nano-obj/src/nano" | grep '(NEEDED)' | sed 's/.*\[\(.*\)\]/\1/' | tr '\n' ' ')
    case "$needed" in
        *libc.so*libncursesw.so.6*|*libncursesw.so.6*libc.so*)
            say nano "dyn: DT_NEEDED $(echo $needed | tr -s ' ')" ;;
        *)
            echo "ports/nano: unexpected DT_NEEDED [$needed]" >&2; exit 1 ;;
    esac
}

do_stage() {
    mkdir -p "$OUT/terminfo/p"
    cp -f "$WORK/nano-obj/src/nano" "$OUT/nano"
    "$PREFIX/bin/x86_64-prismos-strip" --strip-unneeded "$OUT/nano" 2>/dev/null || true
    if [ -f "$NCURSES_OUT/libncursesw.so.6" ]; then
        cp -f "$NCURSES_OUT/libncursesw.so.6" "$OUT/libncursesw.so.6"
    fi
    if [ -f "$NCURSES_OUT/terminfo/p/prism" ]; then
        cp -f "$NCURSES_OUT/terminfo/p/prism" "$OUT/terminfo/p/prism"
    fi
    say stage "staged nano into $OUT"
}

do_verify() {
    [ -x "$WORK/nano-obj-static/src/nano" ] || { echo "ports/nano: static twin missing" >&2; exit 1; }
    [ -x "$OUT/nano" ] || { echo "ports/nano: dynamic nano missing" >&2; exit 1; }
    say verify "ok"
}

case "$STAGE" in
    all)    do_fetch; do_cc; do_nano; do_stage; do_verify ;;
    fetch)  do_fetch ;;
    cc)     do_cc ;;
    nano)   do_nano ;;
    stage)  do_stage ;;
    verify) do_verify ;;
    *) echo "unknown stage: $STAGE" >&2; exit 2 ;;
esac