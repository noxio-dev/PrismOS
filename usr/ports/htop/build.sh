#!/bin/sh
set -e

REPO=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
PREFIX=${PREFIX:-$REPO/build/toolchain/usr}
SYSROOT=$PREFIX/x86_64-prismos
NCURSES_OUT=${NCURSES_OUT:-$REPO/build/ncurses-out}
SRC=${SRC:-$REPO/build/htop-src}
WORK=${WORK:-$REPO/build/htop-native}
OUT=${OUT:-$REPO/build/htop-out}
JOBS=${JOBS:-$(nproc 2>/dev/null || echo 2)}
[ "$JOBS" -gt 8 ] && JOBS=8
HTOP_VER=${HTOP_VER:-3.5.3}
STAGE=all

while [ $# -gt 0 ]; do
    case "$1" in
        --prefix) PREFIX=$2; SYSROOT=$2/x86_64-prismos; shift 2 ;;
        --src)    SRC=$2; shift 2 ;;
        --jobs)   JOBS=$2; shift 2 ;;
        stage)    STAGE=$2; shift 2 ;;
        list)     echo "fetch cc htop stage verify"; exit 0 ;;
        *) echo "usage: $0 [--prefix dir] [--src dir] [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
    esac
done

PATCHES=$REPO/usr/ports/htop/patches
D="htop-$HTOP_VER"
say() { printf '[htop/%s] %s\n' "$1" "$2"; }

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
    echo "ports/htop: $f: download failed or not a tarball" >&2
    exit 1
}

[ -x "$PREFIX/bin/x86_64-prismos-gcc" ] || {
    echo "ports/htop: no toolchain in $PREFIX -- run make mlibc first" >&2
    exit 1
}
[ -f "$SYSROOT/usr/lib/libc.a" ] || {
    echo "ports/htop: no libc.a in sysroot -- run make mlibc first" >&2
    exit 1
}

do_fetch() {
    mkdir -p "$SRC"
    cd "$SRC"
    f="$D.tar.xz"
    if [ ! -f "$f" ]; then
        say fetch "$f"
        fetch_tar "$f" \
            "https://github.com/htop-dev/htop/releases/download/$HTOP_VER/$f" \
            "https://sourceforge.net/projects/htop/files/htop/$HTOP_VER/$f/download"
    fi
    if [ ! -d "$D" ]; then
        say fetch "extracting $f"
        tar xf "$f"
    fi
    if [ -f "$PATCHES/$D-prismos.patch" ]; then
        if patch -d "$D" -p1 -N --no-backup-if-mismatch < "$PATCHES/$D-prismos.patch" >/dev/null 2>&1; then
            say fetch "$D: prismos patch applied"
        else
            say fetch "$D: prismos patch already in place"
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
PORTSYS=${NCURSES_OUT:-$REPO/build/ncurses-out}/usr/lib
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
            -I*|-D*|-U*|-std*) xflags="$xflags $1"; shift ;;
            -g*|-O*|-f*|-W*|-m*|-pedantic*|-c|-pedantic) shift ;;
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

do_htop() {
    [ -f "$NCURSES_OUT/usr/lib/libncursesw.a" ] || {
        echo "ports/htop: missing ncurses in $NCURSES_OUT -- run make ncurses first" >&2
        exit 1
    }
    [ -d "$SRC/$D" ] || do_fetch
    [ -x "$WORK/prism-cc" ] || do_cc
    rm -rf "$WORK/obj"
    mkdir -p "$WORK/obj"
    cd "$WORK/obj"
    BUILD=$(sh "$REPO/usr/ports/toolchain/guess.sh" "$SRC/$D/build-aux/config.guess" x86_64-linux-gnu)
    env PRISM_LINK_MODE=dyn \
        NCURSES_OUT="$NCURSES_OUT" \
        CC="$WORK/prism-cc" \
        AR="$PREFIX/bin/x86_64-prismos-ar" \
        RANLIB="$PREFIX/bin/x86_64-prismos-ranlib" \
        STRIP="$PREFIX/bin/x86_64-prismos-strip" \
        CFLAGS="-O2 -I$NCURSES_OUT/usr/include" \
        LDFLAGS="-L$NCURSES_OUT/usr/lib" \
        CURSES_CFLAGS="-I$NCURSES_OUT/usr/include" \
        CURSES_LIBS="-lncursesw" \
        "$SRC/$D/configure" \
            --build="$BUILD" \
            --host=x86_64-linux-gnu \
            --prefix=/usr \
            --disable-static \
            --disable-hwloc \
            --disable-capabilities \
            --disable-sensors \
            --disable-delay-accounting \
            --disable-taskstats \
            --disable-pcp \
            --disable-libnl3 \
            --disable-libunwind \
            --disable-debug \
            > "$WORK/configure.log" 2>&1 || { tail -30 "$WORK/configure.log"; exit 1; }
    PRISM_LINK_MODE=dyn NCURSES_OUT="$NCURSES_OUT" \
        make -j"$JOBS" > "$WORK/build.log" 2>&1 || { tail -40 "$WORK/build.log"; exit 1; }
    [ -x "$WORK/obj/htop" ] || { echo "ports/htop: htop binary missing" >&2; exit 1; }
    needed=$($PREFIX/bin/x86_64-prismos-readelf -dW "$WORK/obj/htop" | grep '(NEEDED)' | sed 's/.*\[\(.*\)\]/\1/' | tr '\n' ' ')
    case "$needed" in
        *libc.so*libncursesw.so.6*|*libncursesw.so.6*libc.so*)
            say htop "dyn: DT_NEEDED $(echo $needed | tr -s ' ')" ;;
        *)
            echo "ports/htop: unexpected DT_NEEDED [$needed]" >&2; exit 1 ;;
    esac
}

do_stage() {
    mkdir -p "$OUT"
    cp -f "$WORK/obj/htop" "$OUT/htop"
    "$PREFIX/bin/x86_64-prismos-strip" --strip-all "$OUT/htop" 2>/dev/null || true
    say stage "staged htop into $OUT"
}

do_verify() {
    [ -x "$OUT/htop" ] || { echo "ports/htop: $OUT/htop missing" >&2; exit 1; }
    say verify "ok"
}

case "$STAGE" in
    all)    do_fetch; do_cc; do_htop; do_stage; do_verify ;;
    fetch)  do_fetch ;;
    cc)     do_cc ;;
    htop)   do_htop ;;
    stage)  do_stage ;;
    verify) do_verify ;;
    *) echo "unknown stage: $STAGE" >&2; exit 2 ;;
esac
