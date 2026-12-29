#!/bin/sh
set -eu

# ---- PrismOS paths ------------------------------------------------------------

REPO=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
B="$REPO/build"

PREFIX=/usr
TARGET=x86_64-prismos

SYSROOT="$B/xorg-native/sysroot"
SRC="$B/xorg-src"
WORK="$B/xterm-native"
OUT="$B/xterm-out"
TOOLCHAIN_BIN="$B/toolchain/usr/bin"

DYNCC="$REPO/usr/ports/xserver/prism-dyncc"
JOBS=${JOBS:-$(getconf _NPROCESSORS_ONLN 2>/dev/null || echo 4)}

# ---- xterm source -------------------------------------------------------------

MIRROR=https://invisible-mirror.net/archives/xterm
XTERM_TAR=xterm-412.tgz
XTERM_DIR=xterm-412

# ---- helpers ------------------------------------------------------------------

say() {
    printf '[xterm/%s] %s\n' "$1" "$2"
}

die() {
    printf '[xterm/error] %s\n' "$*" >&2
    exit 1
}

fetch_tar() {
    url=$1
    dest=$2

    if [ ! -f "$dest" ]; then
        mkdir -p "$(dirname "$dest")"
        say fetch "downloading $(basename "$dest")"
        curl -fL --retry 3 "$url" -o "$dest"
    fi
}

extract_tar() {
    archive=$1
    directory=$2

    if [ ! -d "$directory" ]; then
        mkdir -p "$directory"
        tar -xf "$archive" -C "$directory" --strip-components=1
    fi
}

patch_triplet() {
    sd=$1
    tarball="$SRC/$XTERM_TAR"

    for sub in "$sd/config.sub" "$sd/support/config.sub"; do
        [ -f "$sub" ] || continue
        if ! sh -n "$sub" 2>/dev/null && [ -f "$tarball" ]; then
            rel=${sub#"$SRC/"}
            tar -xzf "$tarball" -C "$SRC" "$rel" 2>/dev/null || true
        fi

        python3 - "$sub" <<'EOF'
import re, sys
from pathlib import Path

p = Path(sys.argv[1])
s = p.read_text()

s = re.sub(r'(\|(?:uclinux-gnu\*|nto-qnx\*))\s*\|\s*prismos\*', r'\1', s)

target = r'(\n([ \t]*)abug[ \t]*\\)'
if 'prismos* | \\' not in s and re.search(target, s):
    s = re.sub(target, r'\n\2prismos* | \\\1', s, count=1)

m = re.search(r'(case \$os in\n.*?)(\n\tesac)', s, re.S)
if m and 'prismos*)' not in m.group(1):
    s = s[:m.start(2)] + '\n\t\tprismos*)\n\t\t\tos=prismos\n\t\t\t;;' + s[m.start(2):]

p.write_text(s)
EOF
    done

    for conf in "$sd/configure" "$sd/CFconfigure"; do
        if [ -f "$conf" ] && ! grep -q '\*prismos\*' "$conf"; then
            sed -i 's/(linux\*|gnu\*|k\*bsd\*-gnu|freebsd\*)/(linux*|gnu*|k*bsd*-gnu|freebsd*|*prismos*)/g; s/(linux\*|gnu\*|k\*bsd\*-gnu)/(linux*|gnu*|k*bsd*-gnu|*prismos*)/g' "$conf"
        fi
    done
}

patch_prismos_termios() {
    sd=$1

    python3 - "$sd/xterm_io.h" "$sd/main.c" "$sd/util.c" "$sd/wcwidth.c" <<'EOF'
import sys
from pathlib import Path

io_path = Path(sys.argv[1])
io_src = io_path.read_text()

io_marker = """#if defined(__osf__)
#define USE_POSIX_TERMIOS
#undef SYSV
#endif"""
io_patch = """#if defined(__osf__)
#define USE_POSIX_TERMIOS
#undef SYSV
#endif

#if defined(__prismos__)
#define USE_POSIX_TERMIOS
#define HAVE_POSIX_OPENPT 1
#define HAVE_PTSNAME 1
#define HAVE_GRANTPT_PTY_ISATTY 1
#endif"""

if "#if defined(__prismos__)" not in io_src:
    if io_marker not in io_src:
        raise SystemExit("xterm_io.h: expected __osf__ block not found")
    io_src = io_src.replace(io_marker, io_patch, 1)
    io_path.write_text(io_src)
elif "HAVE_GRANTPT_PTY_ISATTY" not in io_src:
    prismos_marker = """#if defined(__prismos__)
#define USE_POSIX_TERMIOS
#define HAVE_POSIX_OPENPT 1
#define HAVE_PTSNAME 1
#endif"""
    prismos_patch = """#if defined(__prismos__)
#define USE_POSIX_TERMIOS
#define HAVE_POSIX_OPENPT 1
#define HAVE_PTSNAME 1
#define HAVE_GRANTPT_PTY_ISATTY 1
#endif"""
    if prismos_marker in io_src:
        io_src = io_src.replace(prismos_marker, prismos_patch, 1)
        io_path.write_text(io_src)

main_path = Path(sys.argv[2])
main_src = main_path.read_text()

main_marker = """#ifndef __linux__
#ifndef USE_POSIX_TERMIOS
#ifndef USE_ANY_SYSV_TERMIO
#include <sgtty.h>"""
main_patch = """#if !defined(__linux__) && !defined(__prismos__)
#ifndef USE_POSIX_TERMIOS
#ifndef USE_ANY_SYSV_TERMIO
#include <sgtty.h>"""

if "#if !defined(__linux__) && !defined(__prismos__)" not in main_src:
    if main_marker not in main_src:
        raise SystemExit("main.c: expected sgtty.h include block not found")
    main_src = main_src.replace(main_marker, main_patch, 1)

tab3_guard = """#if defined(__prismos__) && !defined(TAB3)
#define TAB3 0
#endif
"""
if "TAB3 0" not in main_src:
    anchor = "#define TABDLY (TAB0|TAB3)"
    if anchor in main_src:
        main_src = main_src.replace(anchor, tab3_guard + anchor, 1)
    else:
        main_src = main_src.replace("TAB0|TAB3", "TAB0", 1)

pty_marker = "    grantpt(screen->respond);"
pty_patch = """#if defined(__prismos__)
    extern int grantpt(int);
    extern int unlockpt(int);
#endif
    grantpt(screen->respond);"""
if "extern int grantpt(int);" not in main_src and pty_marker in main_src:
    main_src = main_src.replace(pty_marker, pty_patch, 1)

# posix_openpt / ptsname are X/Open 6 declarations mlibc hides unless a
# feature macro asks for them; xterm's configure does not set one.
pty_decl_marker = "#include <xterm_io.h>\n"
pty_decl_patch = pty_decl_marker + """
#if defined(__prismos__)
extern int posix_openpt(int);
extern char *ptsname(int);
extern int grantpt(int);
extern int unlockpt(int);
#endif
"""
if "extern int posix_openpt(int);" not in main_src and pty_decl_marker in main_src:
    main_src = main_src.replace(pty_decl_marker, pty_decl_patch, 1)

# devfs is read-only and /dev/pts/<n> is owned by the kernel: chown/chmod
# on the slave node would only print "Cannot chown" (or fail EPERM).
owner_marker = """static void
set_owner(char *device, unsigned uid, unsigned gid, unsigned mode)
{
"""
owner_patch = owner_marker + """#if defined(__prismos__)
    (void) device;
    (void) uid;
    (void) gid;
    (void) mode;
    return;
#endif
"""
if "(void) device;\n    (void) uid;" not in main_src and owner_marker in main_src:
    main_src = main_src.replace(owner_marker, owner_patch, 1)

main_src = main_src.replace("setpgrp(0, 0);", "setpgid(0, 0);")
main_src = main_src.replace("setpgrp(0, pgrp);", "setpgid(0, pgrp);")

# After setsid() the child opens its slave without a controlling terminal;
# TCSETCTTY / TIOCSCTTY makes /dev/tty and job control work in the shell.
ctty_old = "#if ((defined(__GLIBC__) && defined(__FreeBSD_kernel__)) || defined(__GNU__)) && defined(TIOCSCTTY)"
ctty_new = "#if ((defined(__GLIBC__) && defined(__FreeBSD_kernel__)) || defined(__GNU__) || defined(__prismos__)) && defined(TIOCSCTTY)"
if ctty_new not in main_src and ctty_old in main_src:
    main_src = main_src.replace(ctty_old, ctty_new, 1)

main_path.write_text(main_src)

util_path = Path(sys.argv[3])
util_src = util_path.read_text()

wc_marker = "#if defined(HAVE_WCHAR_H) && defined(HAVE_WCWIDTH)\n#include <wchar.h>"
wc_patch = """#if defined(HAVE_WCHAR_H) && defined(HAVE_WCWIDTH)
#include <wchar.h>
#if defined(__prismos__)
extern int wcwidth(wchar_t);
#endif"""
if "extern int wcwidth(wchar_t);" not in util_src and wc_marker in util_src:
    util_src = util_src.replace(wc_marker, wc_patch, 1)
    util_path.write_text(util_src)

wc_file_path = Path(sys.argv[4])
wc_file_src = wc_file_path.read_text()

wc_decl = """#if defined(__prismos__) && defined(HAVE_WCWIDTH)
extern int wcwidth(int);
#endif
result = (wcwidth) (ucs);"""
wc_target = "result = (wcwidth) (ucs);"
if "extern int wcwidth(int);" not in wc_file_src and wc_target in wc_file_src:
    wc_file_src = wc_file_src.replace(wc_target, wc_decl, 1)
    wc_file_path.write_text(wc_file_src)
EOF
}

# ---- fetch --------------------------------------------------------------------

do_fetch() {
    mkdir -p "$SRC"

    fetch_tar "$MIRROR/$XTERM_TAR" "$SRC/$XTERM_TAR"
    extract_tar "$SRC/$XTERM_TAR" "$SRC/$XTERM_DIR"
    patch_triplet "$SRC/$XTERM_DIR"
    patch_prismos_termios "$SRC/$XTERM_DIR"

    say fetch "sources ready: $SRC/$XTERM_DIR"
}

# ---- build --------------------------------------------------------------------

do_build() {
    sd="$SRC/$XTERM_DIR"

    [ -x "$sd/configure" ] || die "configure script missing"
    [ -d "$SYSROOT/usr/include/X11" ] || die "X11 headers missing: $SYSROOT"

    patch_triplet "$sd"
    patch_prismos_termios "$sd"

    # xterm uses the Athena widget library (Xaw).
    # Xpm is disabled for this first minimal build.
    for lib in libX11.so libXt.so libXmu.so libXext.so \
               libXaw.so libxcb.so libXau.so libncursesw.so; do
        [ -f "$SYSROOT/usr/lib/$lib" ] ||
            die "missing dependency: $SYSROOT/usr/lib/$lib"
    done

    [ -x "$DYNCC" ] || die "prism-dyncc missing or not executable: $DYNCC"

    rm -rf "$WORK" "$OUT"
    mkdir -p "$WORK" "$OUT"

    cd "$WORK"

    say xterm "configure --host=$TARGET"

    BUILD=$(sh "$REPO/usr/ports/toolchain/guess.sh" "$sd/config.guess")

    if [ -d "$TOOLCHAIN_BIN" ]; then
        export PATH="$TOOLCHAIN_BIN:$PATH"
    fi

    export PRISM_PREFIX="$B/toolchain/usr"
    export PRISM_PORTSYS="$SYSROOT"
    export CC="$DYNCC"
    export AR="${TARGET}-ar"
    export RANLIB="${TARGET}-ranlib"
    export NM="${TARGET}-nm"
    export STRIP="${TARGET}-strip"

    export CFLAGS="-O2"
    export CPPFLAGS="-I$SYSROOT/usr/include ${PRISM_XTERM_CPPFLAGS:-}"
    export LDFLAGS="-L$SYSROOT/usr/lib"

    # Keep LIBS out of configure so conftest does not fail on -lXaw before
    # feature checks complete; pass it to make for the final link.
    XTERM_LIBS="-lXaw -lXpm -lXmu -lXt -lXext -lX11 -lxcb -lXau -lSM -lICE -lncursesw"
    unset LIBS || true

    export PKG_CONFIG_SYSROOT_DIR="$SYSROOT"
    export PKG_CONFIG_LIBDIR="$SYSROOT/usr/lib/pkgconfig:$SYSROOT/usr/share/pkgconfig"

    # 24-bit TrueColor (ANSI 24) + 256 colors are enabled for the target tty.
    # Xinerama, Xpm icons, Luit and desktop integration remain disabled.
    # The input-method probe links without -lxcb and would answer no: xterm
    # would then never open one, and dead keys would not compose.
    cf_cv_input_method=yes \
    TERMINFO=/usr/share/terminfo \
    "$sd/configure" \
        --build="$BUILD" \
        --host="$TARGET" \
        --prefix="$PREFIX" \
        --with-app-defaults=/etc/X11/app-defaults \
        --enable-256-color \
        --enable-direct-color \
        --enable-ansi-color \
        --disable-regex \
        --disable-imake \
        --disable-narrowproto \
        --disable-luit \
        --disable-freetype \
        --disable-setuid \
        --disable-setgid \
        --disable-desktop \
        --without-xinerama \
        --without-xpm \
        --disable-sixel-graphics \
        --disable-regis-graphics \
        --disable-toolbar \
        --disable-rpath-hack

    say xterm "make -j$JOBS"
    make -j"$JOBS" LIBS="$XTERM_LIBS"

    say xterm "make install"
    make install DESTDIR="$OUT" LIBS="$XTERM_LIBS"

    # Some configurations install the executable in different locations.
    if [ ! -x "$OUT/usr/bin/xterm" ]; then
        found=$(find "$OUT" -type f -name xterm -perm -111 | head -n 1)
        [ -n "$found" ] || die "xterm executable not found after install"

        mkdir -p "$OUT/usr/bin"
        cp "$found" "$OUT/usr/bin/xterm"
    fi

    # Install the upstream app-defaults if configure/make did not stage them.
    mkdir -p "$OUT/etc/X11/app-defaults"
    if [ -f "$sd/XTerm.ad" ] &&
       [ ! -f "$OUT/etc/X11/app-defaults/XTerm" ]; then
        cp "$sd/XTerm.ad" "$OUT/etc/X11/app-defaults/XTerm"
    fi

    # Start the account's configured shell as a login shell.  PrismOS users
    # have /usr/bin/bash in /etc/passwd, so xterm reads /etc/profile and the
    # user's login profile instead of falling back to /bin/sh (BusyBox ash).
    printf '\n*loginShell: true\n' >> "$OUT/etc/X11/app-defaults/XTerm"

    # The image has no font files, only the server's built-in "fixed": the
    # fonts upstream names here are missing, and xterm exits on a BadFont.
    sed -i -E '/^[^!].*[Ff]ont[0-9]*:[[:space:]]*-/d' "$OUT/etc/X11/app-defaults/XTerm"

    # Copy and paste like other terminals; the mouse keeps the X way (select
    # to copy, middle click to paste).
    cat >> "$OUT/etc/X11/app-defaults/XTerm" <<'EOF'

*VT100.Translations: #override \
	Ctrl Shift <Key>C: copy-selection(CLIPBOARD) \n\
	Ctrl Shift <Key>V: insert-selection(CLIPBOARD)
EOF

    chmod 755 "$OUT/usr/bin/xterm"

    say done "staged $OUT/usr/bin/xterm ($(wc -c < "$OUT/usr/bin/xterm") bytes)"
}

do_fetch
do_build

say done "xterm is ready"
