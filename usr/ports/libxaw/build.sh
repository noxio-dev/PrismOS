#!/bin/sh
set -eu

REPO=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
B="$REPO/build"

PREFIX="$B/xorg-native"
SYSROOT="$PREFIX/sysroot"
SRC="$B/xorg-src"
WORK="$B/libxaw-native"
OUT="$B/libxaw-out"

TARGET="x86_64-prismos"
DYNCC="$REPO/usr/ports/xserver/prism-dyncc"

JOBS="${JOBS:-$(getconf _NPROCESSORS_ONLN 2>/dev/null || echo 4)}"

MIRROR="https://xorg.freedesktop.org/releases/individual/lib"
TAR="libXaw-1.0.16.tar.xz"
DIR="libXaw-1.0.16"

PRISM_PREFIX="$B/toolchain/usr"
export PRISM_PREFIX

TOOLBIN="$B/toolchain/usr/bin"
PATH="$TOOLBIN:$PATH"
export PATH

log() {
    printf '[libxaw] %s\n' "$*"
}

die() {
    printf '[libxaw/error] %s\n' "$*" >&2
    exit 1
}

fetch() {
    mkdir -p "$SRC"

    if [ ! -f "$SRC/$TAR" ]; then
        log "downloading $TAR"
        curl -fL "$MIRROR/$TAR" -o "$SRC/$TAR"
    fi

    if [ ! -d "$SRC/$DIR" ]; then
        tar -xf "$SRC/$TAR" -C "$SRC"
    fi

    log "sources ready: $SRC/$DIR"
}

patch_config_sub() {
    local_config_sub="$SRC/libX11-1.8.10/config.sub"

    [ -f "$local_config_sub" ] || return 0

    for sub in \
        "$SRC/$DIR/config.sub" \
        "$SRC/$DIR/build-aux/config.sub"
    do
        if [ -f "$sub" ]; then
            chmod u+w "$sub"
            cp "$local_config_sub" "$sub"
        fi
    done
}

patch_libtool_prismos() {
    sd="$SRC/$DIR"
    macro="$sd/m4/libtool.m4"
    configure="$sd/configure"

    [ -f "$configure" ] || die "missing configure script: $configure"

    log "patching Libtool for PrismOS"

    python3 - "$macro" "$configure" <<'PYTHON'
import re
import sys
from pathlib import Path

macro_path = Path(sys.argv[1])
conf_path = Path(sys.argv[2])

has_macro = macro_path.is_file()
m4 = macro_path.read_text() if has_macro else None
conf = conf_path.read_text()

branch = """prismos*)
  version_type=linux
  need_lib_prefix=no
  need_version=no
  library_names_spec='$libname$release$shared_ext$versuffix $libname$release$shared_ext$major $libname$shared_ext'
  soname_spec='$libname$release$shared_ext$major'
  finish_cmds=
  shlibpath_var=LD_LIBRARY_PATH
  shlibpath_overrides_runpath=no
  hardcode_into_libs=yes
  dynamic_linker='PrismOS ld.so'
  sys_lib_search_path_spec="/lib /usr/lib"
  sys_lib_dlsearch_path_spec="/lib /usr/lib"
  ;;

"""

def remove_wrong_dynamic_branch(text, description):
    marker = "dynamic_linker='PrismOS ld.so'"
    positions = [m.start() for m in re.finditer(re.escape(marker), text)]

    if len(positions) > 1:
        raise SystemExit(
            f"[libxaw/error] {description}: multiple PrismOS dynamic linker definitions ({len(positions)})"
        )

    if not positions:
        print(f"[libxaw] {description}: no old PrismOS branch")
        return text

    pos = positions[0]
    line_start = text.rfind("\n", 0, pos) + 1
    line_end = text.find("\n", pos)
    if line_end < 0:
        line_end = len(text)

    lines_before = text[:line_start].splitlines(keepends=True)
    label_index = None
    for i in range(len(lines_before) - 1, -1, -1):
        stripped = lines_before[i].strip()
        if "prismos" in stripped and stripped.endswith(")"):
            label_index = i
            break

    if label_index is None:
        raise SystemExit(f"[libxaw/error] {description}: cannot locate old PrismOS case label")

    branch_start = sum(len(x) for x in lines_before[:label_index])
    terminator = re.search(r"(?m)^[ \t]*;;[ \t]*(?:\n|$)", text[line_end:])
    if not terminator:
        raise SystemExit(f"[libxaw/error] {description}: cannot locate old PrismOS branch terminator")

    branch_end = line_end + terminator.end()
    print(f"[libxaw] {description}: removed old PrismOS branch ({branch_start}-{branch_end})")
    return text[:branch_start] + text[branch_end:]

def insert_m4_dynamic_branch(text):
    if "dynamic_linker='PrismOS ld.so'" in text:
        raise SystemExit("[libxaw/error] m4: PrismOS dynamic linker branch still exists unexpectedly")

    start = text.find("m4_defun([_LT_SYS_DYNAMIC_LINKER],")
    end = text.find("])# _LT_SYS_DYNAMIC_LINKER", start)
    if start < 0 or end < 0:
        raise SystemExit("[libxaw/error] m4: cannot locate _LT_SYS_DYNAMIC_LINKER")

    section = text[start:end]
    pattern = re.compile(
        r"(?m)^(?P<indent>[ \t]*)"
        r"(?:prismos\* \| )?"
        r"linux\* \| k\*bsd\*-gnu \| kopensolaris\*-gnu \| gnu\*\)"
        r"\n[ \t]*version_type=linux(?:[ \t]+#.*)?$"
    )
    matches = list(pattern.finditer(section))
    if len(matches) != 1:
        raise SystemExit(f"[libxaw/error] m4: expected 1 dynamic linker branch, found {len(matches)}")

    match = matches[0]
    indent = match.group("indent")
    indented = "".join(indent + line if line.strip() else line for line in branch.splitlines(keepends=True))
    section = section[:match.start()] + indented + "\n" + section[match.start():]
    print("[libxaw] m4 dynamic linker: PrismOS branch inserted")
    return text[:start] + section + text[end:]

def insert_configure_dynamic_branch(text):
    pattern = re.compile(
        r"(?m)^(?P<indent>[ \t]*)"
        r"(?:prismos\* \| )?"
        r"linux\* \| k\*bsd\*-gnu \| kopensolaris\*-gnu \| gnu\*\)"
        r"\n[ \t]*version_type=linux(?:[ \t]+#.*)?$"
    )
    matches = list(pattern.finditer(text))
    if len(matches) != 1:
        raise SystemExit(f"[libxaw/error] configure: expected 1 dynamic linker branch, found {len(matches)}")

    match = matches[0]
    indent = match.group("indent")
    indented = "".join(indent + line if line.strip() else line for line in branch.splitlines(keepends=True))
    print("[libxaw] configure dynamic linker: PrismOS branch inserted")
    return text[:match.start()] + indented + "\n" + text[match.start():]

def patch_pattern_all(text, regex_str, replacement, description):
    lines = text.splitlines(keepends=True)
    pattern = re.compile(regex_str)
    guard = re.compile(r"\bprismos\*")
    patched = 0
    out = []

    for line in lines:
        if pattern.match(line) and not guard.search(line):
            out.append(replacement + ("\n" if line.endswith("\n") else ""))
            patched += 1
        else:
            out.append(line)

    if patched == 0:
        if any(guard.search(l) and re.search(r"linux\* \| k\*bsd\*-gnu", l) for l in lines):
            print(f"[libxaw] {description}: already patched")
            return text
        raise SystemExit(f"[libxaw/error] {description}: no matching lines found")

    print(f"[libxaw] {description}: patched {patched} occurrence(s)")
    return "".join(out)

def patch_target(text, name, is_m4):
    # Normalise lines previously touched by generic sed-based ports:
    # "linux* | prismos* | ..." -> "linux* | ...".
    text = re.sub(
        r"linux\* \| (?:prismos\* \| )+",
        "linux* | ",
        text,
    )
    text = remove_wrong_dynamic_branch(text, name)
    text = insert_m4_dynamic_branch(text) if is_m4 else insert_configure_dynamic_branch(text)

    dep_old = "linux* | k*bsd*-gnu | kopensolaris*-gnu | gnu*)\n  lt_cv_deplibs_check_method=pass_all"
    dep_new = "prismos* | linux* | k*bsd*-gnu | kopensolaris*-gnu | gnu*)\n  lt_cv_deplibs_check_method=pass_all"
    if dep_new not in text:
        if text.count(dep_old) != 1:
            raise SystemExit(f"[libxaw/error] {name}: cannot uniquely locate ELF dependency detection")
        text = text.replace(dep_old, dep_new, 1)
        print(f"[libxaw] {name}: ELF dependency detection patched")

    text = patch_pattern_all(
        text,
        r"^[ \t]*linux\* \| k\*bsd\*-gnu \| kopensolaris\*-gnu \| gnu\*\)",
        "    prismos* | linux* | k*bsd*-gnu | kopensolaris*-gnu | gnu*)",
        f"{name} PIC flags",
    )

    text = patch_pattern_all(
        text,
        r"^[ \t]*gnu\* \| linux\* \| tpf\* \| k\*bsd\*-gnu \| kopensolaris\*-gnu\)",
        "    prismos* | gnu* | linux* | tpf* | k*bsd*-gnu | kopensolaris*-gnu)",
        f"{name} shared linker flags",
    )

    if text.count("dynamic_linker='PrismOS ld.so'") != 1:
        raise SystemExit(f"[libxaw/error] {name}: expected exactly one PrismOS dynamic linker definition")

    return text

if has_macro:
    m4 = patch_target(m4, "m4", is_m4=True)
    macro_path.write_text(m4)
else:
    print("[libxaw] m4/libtool.m4 absent, patching configure only")

conf = patch_target(conf, "configure", is_m4=False)
conf_path.write_text(conf)
print("[libxaw] Libtool PrismOS patch completed successfully")
PYTHON
}

check_deps() {
    [ -x "$DYNCC" ] || die "missing compiler wrapper: $DYNCC"
    [ -d "$SYSROOT/usr/include/X11" ] || die "missing X11 headers"

    for lib in libX11.so libXt.so libXmu.so libXext.so; do
        [ -e "$SYSROOT/usr/lib/$lib" ] ||
            die "missing dependency: $SYSROOT/usr/lib/$lib"
    done
}

touch_autotools_timestamps() {
    sd="$SRC/$DIR"
    # one date for all: make would otherwise want automake for the older ones
    touch "$sd/aclocal.m4"
    find "$sd" \( -name configure -o -name Makefile.in -o -name config.h.in \) \
        -exec touch -r "$sd/aclocal.m4" {} +
}

build() {
    sd="$SRC/$DIR"

    check_deps

    rm -rf "$WORK" "$OUT"
    mkdir -p "$WORK" "$OUT"

    cd "$WORK"

    BUILD=$(sh "$REPO/usr/ports/toolchain/guess.sh" "$sd/config.guess")

    # before configure, whose results must be the newest
    touch_autotools_timestamps

    log "configure --host=$TARGET"

    env \
        CC="$DYNCC" \
        AR="${TARGET}-ar" \
        RANLIB="${TARGET}-ranlib" \
        NM="${TARGET}-nm" \
        STRIP="${TARGET}-strip" \
        CFLAGS="-O2 -fPIC" \
        CPPFLAGS="-I$SYSROOT/usr/include" \
        LDFLAGS="-L$SYSROOT/usr/lib" \
        PKG_CONFIG_PATH="$SYSROOT/usr/lib/pkgconfig:$SYSROOT/usr/share/pkgconfig" \
        PKG_CONFIG_LIBDIR="$SYSROOT/usr/lib/pkgconfig:$SYSROOT/usr/share/pkgconfig" \
        PKG_CONFIG_SYSROOT_DIR="$SYSROOT" \
        lt_cv_deplibs_check_method=pass_all \
        lt_cv_file_magic_cmd='/usr/bin/file' \
        lt_cv_file_magic_test_file=/bin/sh \
        "$sd/configure" \
            --build="$BUILD" \
            --host="$TARGET" \
            --prefix=/usr \
            --libdir=/usr/lib \
            --disable-dependency-tracking \
            --disable-nls \
            --disable-rpath \
            --enable-shared \
            --disable-static

    log "checking generated Libtool configuration"
    grep -Eq '^deplibs_check_method="?pass_all"?$' libtool ||
        die "Libtool did not enable ELF dependency checking"
    grep -q '^build_libtool_libs=yes' libtool ||
        die "Libtool did not enable shared libraries"
    grep -q ' -shared ' libtool ||
        die "Libtool shared linker command is missing"

    log "make -j$JOBS"
    make -j"$JOBS" AM_UPDATE_INFO_DIR=no

    log "make install"
    make install DESTDIR="$OUT" AM_UPDATE_INFO_DIR=no

    [ -L "$OUT/usr/lib/libXaw.so" ] || die "libXaw.so symlink was not installed"
    [ -e "$OUT/usr/lib/libXaw.so" ] || die "libXaw.so points to a missing library (check libXaw7.so*)"
    [ -d "$OUT/usr/include/X11/Xaw" ] || die "Xaw headers were not installed"

    mkdir -p "$SYSROOT/usr/lib" "$SYSROOT/usr/include"
    cp -a "$OUT/usr/lib/." "$SYSROOT/usr/lib/"
    cp -a "$OUT/usr/include/." "$SYSROOT/usr/include/"

    log "installed libXaw into $SYSROOT"
}

fetch
patch_config_sub
patch_libtool_prismos
build

log "done"