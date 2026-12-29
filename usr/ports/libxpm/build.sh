#!/bin/sh
set -eu

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
B=$REPO/build

PREFIX=$B/xorg-native
SYSROOT=$PREFIX/sysroot
SRC=$B/xorg-src
WORK=$B/libxpm-native
OUT=$B/libxpm-out

TARGET=x86_64-prismos
DYNCC=$REPO/usr/ports/xserver/prism-dyncc

JOBS=${JOBS:-$(getconf _NPROCESSORS_ONLN 2>/dev/null || echo 4)}

MIRROR=https://xorg.freedesktop.org/releases/individual/lib
TAR=libXpm-3.5.17.tar.xz
DIR=libXpm-3.5.17

PRISM_PREFIX="$B/toolchain/usr"
export PRISM_PREFIX

TOOLBIN=$B/toolchain/usr/bin
PATH="$TOOLBIN:$PATH"
export PATH

log() {
    printf '[libxpm] %s\n' "$*"
}

die() {
    printf '[libxpm/error] %s\n' "$*" >&2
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
    sd=$SRC/$DIR
    macro="$sd/m4/libtool.m4"
    configure="$sd/configure"

    [ -f "$macro" ] || die "missing Libtool macro: $macro"
    [ -f "$configure" ] || die "missing configure script"

    log "patching Libtool for PrismOS"

    python3 - "$macro" "$configure" <<'PYTHON'
import sys
import re
from pathlib import Path

macro = Path(sys.argv[1])
configure = Path(sys.argv[2])

m4 = macro.read_text()
conf = configure.read_text()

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

# --------------------------------------------------
# 1. Remove the misplaced PrismOS dynamic linker case.
# --------------------------------------------------


def remove_wrong_dynamic_branch(text, description):
    marker = "dynamic_linker='PrismOS ld.so'"
    positions = [m.start() for m in re.finditer(re.escape(marker), text)]

    if len(positions) > 1:
        raise SystemExit(
            f"[libxpm/error] {description}: "
            f"multiple PrismOS dynamic linker definitions ({len(positions)})"
        )

    if not positions:
        print(f"[libxpm] {description}: no old PrismOS branch")
        return text

    pos = positions[0]

    # Find the line containing the dynamic_linker assignment.
    line_start = text.rfind("\n", 0, pos) + 1
    line_end = text.find("\n", pos)
    if line_end < 0:
        line_end = len(text)

    # Find the nearest preceding case label containing "prismos".
    lines_before = text[:line_start].splitlines(keepends=True)
    label_index = None

    for i in range(len(lines_before) - 1, -1, -1):
        line = lines_before[i]
        stripped = line.strip()

        if "prismos" in stripped and stripped.endswith(")"):
            label_index = i
            break

    if label_index is None:
        raise SystemExit(
            f"[libxpm/error] {description}: "
            "cannot locate the old PrismOS case label"
        )

    branch_start = sum(len(x) for x in lines_before[:label_index])

    # Find the first case terminator after the dynamic_linker line.
    terminator = re.search(r"(?m)^[ \t]*;;[ \t]*(?:\n|$)", text[line_end:])
    if not terminator:
        raise SystemExit(
            f"[libxpm/error] {description}: "
            "cannot locate the old PrismOS branch terminator"
        )

    branch_end = line_end + terminator.end()

    print(
        f"[libxpm] {description}: removed old PrismOS branch "
        f"({branch_start}-{branch_end})"
    )

    return text[:branch_start] + text[branch_end:]

# Normalise lines previously touched by generic sed-based ports:
# "linux* | prismos* | ..." -> "linux* | ...".
m4 = re.sub(r"linux\* \| (?:prismos\* \| )+", "linux* | ", m4)
conf = re.sub(r"linux\* \| (?:prismos\* \| )+", "linux* | ", conf)

m4 = remove_wrong_dynamic_branch(m4, "m4")
conf = remove_wrong_dynamic_branch(conf, "configure")


# --------------------------------------------------
# 2. Insert PrismOS in the actual dynamic linker case.
# --------------------------------------------------

def insert_dynamic_branch(text, description):
    if "dynamic_linker='PrismOS ld.so'" in text:
        raise SystemExit(
            f"[libxpm/error] {description}: "
            "PrismOS dynamic linker branch still exists unexpectedly"
        )

    # Match the Linux ELF branch specifically by its following
    # version_type assignment. This excludes _LT_CHECK_MAGIC_METHOD.
    pattern = re.compile(
        r"(?m)^(?P<indent>[ \t]*)"
        r"(?:prismos\* \| )?"
        r"linux\* \| k\*bsd\*-gnu \| kopensolaris\*-gnu \| gnu\*\)"
        r"\n[ \t]*version_type=linux(?:[ \t]+#.*)?$"
    )

    matches = list(pattern.finditer(text))

    if len(matches) != 1:
        raise SystemExit(
            f"[libxpm/error] {description}: "
            f"expected one dynamic linker Linux/ELF branch, found {len(matches)}"
        )

    match = matches[0]
    indent = match.group("indent")

    # Indent the PrismOS case at the same level as the Linux case.
    indented = "".join(
        indent + line if line.strip() else line
        for line in branch.splitlines(keepends=True)
    )

    text = text[:match.start()] + indented + "\n" + text[match.start():]

    print(f"[libxpm] {description}: PrismOS branch inserted")
    return text

def insert_configure_dynamic_branch(text):
    # Dans configure, la vraie sélection du chargeur dynamique
    # est celle qui définit version_type=linux avec le commentaire
    # généré par Libtool. La détection des dépendances est ailleurs.
    pattern = re.compile(
        r"(?m)^(?P<indent>[ \t]*)"
        r"(?:prismos\* \| )?"
        r"linux\* \| k\*bsd\*-gnu \| kopensolaris\*-gnu \| gnu\*\)"
        r"\n[ \t]*"
        r"version_type=linux(?:[ \t]+#.*)?$"
    )

    matches = list(pattern.finditer(text))

    if len(matches) != 1:
        raise SystemExit(
            "[libxpm/error] configure: expected exactly one "
            f"dynamic linker Linux/ELF branch, found {len(matches)}"
        )

    match = matches[0]
    indent = match.group("indent")

    indented = "".join(
        indent + line if line.strip() else line
        for line in branch.splitlines(keepends=True)
    )

    text = text[:match.start()] + indented + "\n" + text[match.start():]

    print("[libxpm] configure dynamic linker: PrismOS branch inserted")
    return text

# In the m4 source, restrict insertion to _LT_SYS_DYNAMIC_LINKER.
start = m4.find("m4_defun([_LT_SYS_DYNAMIC_LINKER],")
end = m4.find("])# _LT_SYS_DYNAMIC_LINKER", start)

if start < 0 or end < 0:
    raise SystemExit("[libxpm/error] cannot locate _LT_SYS_DYNAMIC_LINKER")

section = m4[start:end]
section = insert_dynamic_branch(section, "m4 dynamic linker")
m4 = m4[:start] + section + m4[end:]

# configure is generated shell code. The version_type anchor uniquely
# identifies the dynamic linker case, unlike the dependency-check case.
conf = insert_configure_dynamic_branch(conf)


# --------------------------------------------------
# 3. Ensure PrismOS is recognized by ELF dependency detection.
# --------------------------------------------------

dep_old = (
    "linux* | k*bsd*-gnu | kopensolaris*-gnu | gnu*)\n"
    "  lt_cv_deplibs_check_method=pass_all"
)

dep_new = (
    "prismos* | linux* | k*bsd*-gnu | kopensolaris*-gnu | gnu*)\n"
    "  lt_cv_deplibs_check_method=pass_all"
)

for name, text in (("m4", m4), ("configure", conf)):
    if dep_new not in text:
        if text.count(dep_old) != 1:
            raise SystemExit(
                f"[libxpm/error] {name}: cannot uniquely locate "
                "ELF dependency detection"
            )

        text = text.replace(dep_old, dep_new, 1)
        print(f"[libxpm] {name}: ELF dependency detection patched")
    else:
        print(f"[libxpm] {name}: ELF dependency detection already patched")

    if name == "m4":
        m4 = text
    else:
        conf = text


# --------------------------------------------------
# 4. PIC compiler flags.
# --------------------------------------------------

def patch_case_lines(text, pattern, replacement, marker, description):
    patched, count = re.subn(pattern, replacement, text, flags=re.M)
    if count:
        print(f"[libxpm] {description}: patched {count} occurrence(s)")
        return patched
    if marker in text:
        print(f"[libxpm] {description}: already patched")
        return text
    raise SystemExit(f"[libxpm/error] {description}: no matching lines found")


m4 = patch_case_lines(
    m4,
    r"^([ \t]*)linux\* \| k\*bsd\*-gnu \| kopensolaris\*-gnu \| gnu\*\)$",
    r"\1prismos* | linux* | k*bsd*-gnu | kopensolaris*-gnu | gnu*)",
    "prismos* | linux* | k*bsd*-gnu | kopensolaris*-gnu | gnu*)",
    "m4 PIC flags",
)

conf = patch_case_lines(
    conf,
    r"^([ \t]*)linux\* \| k\*bsd\*-gnu \| kopensolaris\*-gnu \| gnu\*\)$",
    r"\1prismos* | linux* | k*bsd*-gnu | kopensolaris*-gnu | gnu*)",
    "prismos* | linux* | k*bsd*-gnu | kopensolaris*-gnu | gnu*)",
    "configure PIC flags",
)


# --------------------------------------------------
# 5. Shared-library linker flags.
# --------------------------------------------------

m4 = patch_case_lines(
    m4,
    r"^([ \t]*)gnu\* \| linux\* \| tpf\* \| k\*bsd\*-gnu \| kopensolaris\*-gnu\)$",
    r"\1prismos* | gnu* | linux* | tpf* | k*bsd*-gnu | kopensolaris*-gnu)",
    "prismos* | gnu* | linux* | tpf* | k*bsd*-gnu | kopensolaris*-gnu)",
    "m4 shared linker flags",
)

conf = patch_case_lines(
    conf,
    r"^([ \t]*)gnu\* \| linux\* \| tpf\* \| k\*bsd\*-gnu \| kopensolaris\*-gnu\)$",
    r"\1prismos* | gnu* | linux* | tpf* | k*bsd*-gnu | kopensolaris*-gnu)",
    "prismos* | gnu* | linux* | tpf* | k*bsd*-gnu | kopensolaris*-gnu)",
    "configure shared linker flags",
)


# --------------------------------------------------
# 6. Final sanity checks.
# --------------------------------------------------

for name, text in (("m4", m4), ("configure", conf)):
    if text.count("dynamic_linker='PrismOS ld.so'") != 1:
        raise SystemExit(
            f"[libxpm/error] {name}: expected exactly one PrismOS "
            "dynamic linker definition"
        )

    if "prismos* | linux* | k*bsd*-gnu | kopensolaris*-gnu | gnu*)" not in text:
        raise SystemExit(
            f"[libxpm/error] {name}: PrismOS ELF dependency case missing"
        )

macro.write_text(m4)
configure.write_text(conf)

print("[libxpm] Libtool PrismOS patch completed successfully")
PYTHON

    log "Libtool PrismOS support ready"
}

check_deps() {
    [ -x "$DYNCC" ] || die "missing compiler wrapper: $DYNCC"
    [ -d "$SYSROOT/usr/include/X11" ] || die "missing X11 headers"

    for lib in libX11.so libXext.so; do
        [ -e "$SYSROOT/usr/lib/$lib" ] ||
            die "missing dependency: $SYSROOT/usr/lib/$lib"
    done
}

build() {
    sd=$SRC/$DIR

    check_deps

    rm -rf "$WORK" "$OUT"
    mkdir -p "$WORK" "$OUT"

    cd "$WORK"

    BUILD=$(sh "$REPO/usr/ports/toolchain/guess.sh" "$sd/config.guess")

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
            --disable-static \
            --enable-shared

    # Prevent make from trying to regenerate Autotools files.
    touch \
        "$sd/aclocal.m4" \
        "$sd/configure" \
        "$sd/Makefile.in" \
        "$sd/src/Makefile.in" \
        "$sd/include/Makefile.in" \
        "$sd/doc/Makefile.in" \
        "$sd/man/Makefile.in" \
        "$sd/sxpm/Makefile.in" \
        "$sd/cxpm/Makefile.in" \
        "$sd/test/Makefile.in"

    log "checking generated Libtool configuration"

    grep -Eq '^deplibs_check_method="?pass_all"?$' libtool ||
        die "Libtool did not enable ELF dependency checking"

    grep -q '^build_libtool_libs=yes' libtool ||
        die "Libtool did not enable shared libraries"

    grep -q ' -shared ' libtool ||
        die "Libtool shared linker command is missing"

    log "building libXpm only"

    make -C src -j"$JOBS" \
        am__skip_mode=maintainer-mode \
        AM_UPDATE_INFO_DIR=no

    log "installing libXpm"

    make -C src install DESTDIR="$OUT"
    make -C include install DESTDIR="$OUT"

    mkdir -p "$OUT/usr/lib/pkgconfig"
    cp xpm.pc "$OUT/usr/lib/pkgconfig/xpm.pc"

    [ -e "$OUT/usr/lib/libXpm.so" ] ||
        die "libXpm.so was not installed"

    [ -f "$OUT/usr/lib/pkgconfig/xpm.pc" ] ||
        die "xpm.pc was not installed"

    mkdir -p "$SYSROOT/usr/lib" "$SYSROOT/usr/include"

    cp -a "$OUT/usr/lib/." "$SYSROOT/usr/lib/"
    cp -a "$OUT/usr/include/." "$SYSROOT/usr/include/"

    log "installed libXpm into $SYSROOT"
}

fetch
patch_config_sub
patch_libtool_prismos
build

log "done"