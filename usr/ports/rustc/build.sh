#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# The rustc port (simple, UNTESTED): Rust 1.100.1's compiler, cross-aware,
# taught a new tier-3 target, x86_64-unknown-prismos, and the standard
# library built for it on top of mlibc.
#
# What "simple" means here:
#   - the compiler itself runs on the BUILD HOST (a Linux x86_64 box);
#     it is a cross compiler producing PrismOS executables.  Running
#     rustc ON PrismOS would need a cross-built LLVM and a self-hosted
#     toolchain -- out of scope, see README.md.
#   - the target is wired like Managarm's (os + env=mlibc, family unix);
#     the libc crate gets a `prismos` module started from its Redox one
#     (a POSIX/mlibc-shaped ABI) plus an `mlibc` entry in src/new.
#   - linking goes through build/toolchain/usr/bin/x86_64-prismos-gcc.
#
# This script has NOT been run.  Expect to iterate on the libc module
# (struct layouts / constants against ports/mlibc's abi-bits) and on
# std's per-OS cfg lists.
#
# Usage:
#   sh usr/ports/rustc/build.sh               # every stage, in order
#   sh usr/ports/rustc/build.sh stage <name>  # one stage
#   sh usr/ports/rustc/build.sh list
#
# Environment / flags:
#   --prefix <dir>   toolchain prefix (default build/toolchain/usr)
#   --src <dir>      sources directory (default build/rustc-src)
#   --jobs <n>       parallel jobs (default nproc, capped at 8)
#   RUST_VER         default 1.100.1
#   LIBC_VER         default 0.2.189 (the libc crate std 1.100.1 pins)
#
# Requirements: whatever `make mlibc` needed, plus a host C/C++ compiler,
# python3, cmake, ninja, git, curl, xz, and ~25 GB of disk (LLVM build).
set -e

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
PREFIX=$REPO/build/toolchain/usr
SYSROOT=$PREFIX/x86_64-prismos
SRC=$REPO/build/rustc-src
WORK=$REPO/build/rustc-native
OUT=$REPO/build/rustc-out
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8
RUST_VER=${RUST_VER:-1.100.1}
LIBC_VER=${LIBC_VER:-0.2.189}
TARGET=x86_64-unknown-prismos
STAGE=all

while [ $# -gt 0 ]; do
        case "$1" in
        --prefix) PREFIX=$2; SYSROOT=$2/x86_64-prismos; shift 2 ;;
        --src)    SRC=$2; shift 2 ;;
        --jobs)   JOBS=$2; shift 2 ;;
        stage)    STAGE=$2; shift 2 ;;
        list)     echo "fetch patch configure build stage"; exit 0 ;;
        *) echo "usage: $0 [--prefix dir] [--src dir] [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
        esac
done

OVERLAY=$REPO/usr/ports/rustc/overlay
say() { printf '[rustc/%s] %s\n' "$1" "$2"; }

fetch_tar() { # file url
        f=$1
        if curl -sS -fL --retry 3 -o "$f.part" "$2" && tar tf "$f.part" >/dev/null 2>&1; then
                mv "$f.part" "$f"
        else
                rm -f "$f.part"
                echo "ports/rustc: $f: the download failed or is not a tarball" >&2
                exit 1
        fi
}

[ -x "$PREFIX/bin/x86_64-prismos-gcc" ] || {
        echo "ports/rustc: no toolchain in $PREFIX -- run \`make mlibc\` first" >&2
        exit 1
}
[ -f "$SYSROOT/usr/lib/libc.a" ] || {
        echo "ports/rustc: no libc.a in the sysroot -- run \`make mlibc\` first" >&2
        exit 1
}

# ---- stage: fetch ----------------------------------------------------------
do_fetch() {
        mkdir -p "$SRC"
        cd "$SRC"
        if [ ! -f "rustc-$RUST_VER-src.tar.xz" ]; then
                say fetch "rustc $RUST_VER"
                fetch_tar "rustc-$RUST_VER-src.tar.xz" \
                        "https://static.rust-lang.org/dist/rustc-$RUST_VER-src.tar.xz"
        fi
        if [ ! -f "libc-$LIBC_VER.tar.gz" ]; then
                say fetch "libc crate $LIBC_VER"
                fetch_tar "libc-$LIBC_VER.tar.gz" \
                        "https://github.com/rust-lang/libc/archive/refs/tags/$LIBC_VER.tar.gz"
        fi
}

# ---- std / libc follow-up patches -------------------------------------------
# std's per-OS cfg lists do not know `prismos`.  Each edit asserts that its
# anchor exists (a moved anchor stops the build instead of silently doing
# nothing) and is guarded by its own stamp, so it also applies to a tree the
# first patch stage already touched.
do_patch_std() {
        R=$SRC/rustc-$RUST_VER-src
        L=$SRC/libc-$LIBC_VER
        [ -f "$R/.prismos-std-patched3" ] && return 0
        say patch "std: prismos in the per-OS cfg lists (os, args, random, thread, paths, process)"
        python3 - "$R/library/std/src" "$L" <<'PY'
import sys
S, L = sys.argv[1], sys.argv[2]
def sub(path, old, new, count=1):
    s = open(path).read()
    if new in s:        # already applied (the stage is re-run on patched trees)
        return
    n = s.count(old)
    if n != count:
        sys.exit("ports/rustc: %s: expected %d x %r, found %d" % (path, count, old, n))
    open(path, "w").write(s.replace(old, new))

# os::unix::platform -> reuse std::os::redox (unix-flavoured fs/raw
# extension traits over libc::stat) until prismos grows its own module.
sub(S + "/os/mod.rs",
    '#[cfg(target_os = "redox")]\npub mod redox;',
    '#[cfg(any(target_os = "redox", target_os = "prismos"))]\npub mod redox;')
sub(S + "/os/unix/mod.rs",
    '    #[cfg(target_os = "redox")]\n    pub use crate::os::redox::*;',
    '    #[cfg(any(target_os = "redox", target_os = "prismos"))]\n    pub use crate::os::redox::*;')

# argc/argv from the C runtime (mlibc passes them to .init_array functions
# like glibc): join the list of OSes using the `imp` that reads them.
sub(S + "/sys/args/unix.rs",
    '    target_os = "redox",\n',
    '    target_os = "redox",\n    target_os = "prismos",\n')

# randomness: the legacy unix reader (/dev/urandom) -- no libc additions.
sub(S + "/sys/random/mod.rs",
    'any(target_os = "aix", target_os = "hurd", target_os = "nto", target_os = "qnx") =>',
    'any(target_os = "aix", target_os = "hurd", target_os = "nto", target_os = "qnx", target_os = "prismos") =>')

# thread names: no pthread_setname_np in the libc module -> unsupported::set_name
sub(S + "/sys/thread/mod.rs",
    '            target_os = "redox",\n',
    '            target_os = "redox",\n            target_os = "prismos",\n', count=2)

# std/build.rs: without this the std is built `restricted_std` (unstable)
sub(S + "/../build.rs",
    '        || target_os == "redox"\n',
    '        || target_os == "redox"\n        || target_os == "prismos"\n')

# errno: mlibc spells it __errno_location (like glibc); without this std
# links against a symbol called `errno_location`
sub(S + "/sys/io/error/unix.rs",
    '            target_os = "teeos",\n        ),\n        link_name = "__errno_location"',
    '            target_os = "teeos",\n            target_os = "prismos",\n        ),\n        link_name = "__errno_location"')

# unwinding: the libunwind crate has no link attribute for an unknown OS, so
# nothing provides _Unwind_*.  Link the toolchain's static libgcc_eh.
sub(S + "/../../unwind/src/lib.rs",
    '#[cfg(target_os = "redox")]\n#[link(name = "gcc_eh", kind = "static", modifiers = "-bundle", cfg(target_feature = "crt-static"))]\n#[link(name = "gcc_s", cfg(not(target_feature = "crt-static")))]\nunsafe extern "C" {}\n',
    '#[cfg(target_os = "redox")]\n#[link(name = "gcc_eh", kind = "static", modifiers = "-bundle", cfg(target_feature = "crt-static"))]\n#[link(name = "gcc_s", cfg(not(target_feature = "crt-static")))]\nunsafe extern "C" {}\n\n#[cfg(target_os = "prismos")]\n#[link(name = "gcc_eh", kind = "static", modifiers = "-bundle")]\nunsafe extern "C" {}\n')

# current_exe: not implemented yet
sub(S + "/sys/paths/unix.rs",
    '#[cfg(target_os = "l4re")]\npub fn current_exe()',
    '#[cfg(any(target_os = "l4re", target_os = "prismos"))]\npub fn current_exe()')

# setgroups is not declared by the libc module (yet)
sub(S + "/sys/process/unix/unix.rs",
    '#[cfg(not(target_os = "redox"))]',
    '#[cfg(not(any(target_os = "redox", target_os = "prismos")))]', count=2)

# libc: the s! macro already adds repr(C); drop the explicit duplicates that
# the Redox module carried (harmless warnings, 13 of them).
p = L + "/src/unix/prismos/mod.rs"
s = open(p).read()
s = s.replace("    #[repr(C)]\n    #[repr(align(", "    #[repr(align(")
open(p, "w").write(s)
PY
        touch "$R/.prismos-std-patched3"
}

# ---- stage: patch ----------------------------------------------------------
# Teach the compiler the target, and the vendored libc crate the OS.
# Idempotent: a stamp guards the sources, `rm -rf build/rustc-src/rustc-*`
# starts over.
do_patch() {
        [ -f "$SRC/rustc-$RUST_VER-src.tar.xz" ] || do_fetch
        cd "$SRC"
        if [ ! -d "rustc-$RUST_VER-src" ]; then
                say patch "unpacking rustc"
                tar xf "rustc-$RUST_VER-src.tar.xz"
        fi
        [ -f "rustc-$RUST_VER-src/.prismos-patched" ] && { do_patch_std; return 0; }
        R=$SRC/rustc-$RUST_VER-src
        SPEC=$R/compiler/rustc_target/src/spec

        say patch "compiler: the x86_64-unknown-prismos target"
        cp "$OVERLAY/base_prismos.rs" "$SPEC/base/prismos.rs"
        cp "$OVERLAY/x86_64_unknown_prismos.rs" "$SPEC/targets/x86_64_unknown_prismos.rs"
        # base/mod.rs: register the base options
        sed -i 's/^pub(crate) mod managarm_mlibc;$/&\npub(crate) mod prismos;/' "$SPEC/base/mod.rs"
        # spec/mod.rs: the target list entry and the Os variant
        sed -i 's/^\(\s*\)("x86_64-unknown-managarm-mlibc", x86_64_unknown_managarm_mlibc),$/&\n\1("x86_64-unknown-prismos", x86_64_unknown_prismos),/' "$SPEC/mod.rs"
        sed -i 's/^\(\s*\)Managarm = "managarm",$/&\n\1Prismos = "prismos",/' "$SPEC/mod.rs"
        grep -q 'x86_64_unknown_prismos' "$SPEC/mod.rs" \
                && grep -q 'Prismos = "prismos"' "$SPEC/mod.rs" \
                && grep -q 'mod prismos' "$SPEC/base/mod.rs" \
                || { echo "ports/rustc: the compiler patch did not apply (anchors moved?)" >&2; exit 1; }

        say patch "libc crate $LIBC_VER: the prismos OS and the mlibc env"
        if [ ! -d "$SRC/libc-$LIBC_VER" ]; then
                tar xf "libc-$LIBC_VER.tar.gz"
        fi
        L=$SRC/libc-$LIBC_VER
        mkdir -p "$L/src/unix/prismos" "$L/src/new/mlibc"
        # the OS module starts from Redox's: a small POSIX ABI on a
        # relibc-shaped C library.  Types and constants MUST be
        # re-checked against usr/ports/mlibc's abi-bits.
        cp "$L/src/unix/redox/mod.rs" "$L/src/unix/prismos/mod.rs"
        cp "$OVERLAY/libc_mlibc_mod.rs" "$L/src/new/mlibc/mod.rs"
        cp "$OVERLAY/libc_mlibc_unistd.rs" "$L/src/new/mlibc/unistd.rs"
        python3 - "$L" <<'PY'
import sys
L = sys.argv[1]
def sub(path, old, new):
    s = open(path).read()
    if old not in s:
        sys.exit("ports/rustc: anchor not found in " + path)
    open(path, "w").write(s.replace(old, new, 1))
sub(L + "/src/new/mod.rs",
    '    } else if #[cfg(target_env = "relibc")] {\n'
    '        mod relibc;\n'
    '        pub(crate) use relibc::*;\n',
    '    } else if #[cfg(target_env = "relibc")] {\n'
    '        mod relibc;\n'
    '        pub(crate) use relibc::*;\n'
    '    } else if #[cfg(target_env = "mlibc")] {\n'
    '        mod mlibc;\n'
    '        pub(crate) use mlibc::*;\n')
sub(L + "/src/unix/mod.rs",
    '    } else if #[cfg(target_os = "redox")] {\n'
    '        mod redox;\n'
    '        pub use self::redox::*;\n',
    '    } else if #[cfg(target_os = "redox")] {\n'
    '        mod redox;\n'
    '        pub use self::redox::*;\n'
    '    } else if #[cfg(target_os = "prismos")] {\n'
    '        mod prismos;\n'
    '        pub use self::prismos::*;\n')
PY
        # std (and the whole sysroot workspace) take libc from this tree
        printf '\n# PrismOS: libc with the prismos target\nlibc = { path = "%s" }\n' "$L" \
                >> "$R/library/Cargo.toml"
        touch "$R/.prismos-patched"
        do_patch_std
}

# ---- stage: configure ------------------------------------------------------
do_configure() {
        [ -f "$SRC/rustc-$RUST_VER-src/.prismos-patched" ] || do_patch
        mkdir -p "$WORK"
        cat > "$WORK/config.toml" <<TOML
# generated by usr/ports/rustc/build.sh -- do not edit
change-id = "ignore"

[llvm]
download-ci-llvm = false
ninja = true
targets = "X86"
experimental-targets = ""
static-libstdcpp = false

[build]
build-dir = "$WORK/build"
target = ["x86_64-unknown-linux-gnu", "$TARGET"]
docs = false
extended = false
tools = []
sanitizers = false
profiler = false
vendor = false
submodules = false
jobs = $JOBS

[install]
prefix = "$OUT"

[rust]
channel = "stable"
lld = false
llvm-tools = false
deny-warnings = false
codegen-tests = false
# NOTE: panic=unwind needs an unwinder in the sysroot (libgcc_s / libunwind);
# whether the PrismOS toolchain provides one is unchecked.

[target.$TARGET]
cc = "$PREFIX/bin/x86_64-prismos-gcc"
cxx = "$PREFIX/bin/x86_64-prismos-g++"
ar = "$PREFIX/bin/x86_64-prismos-ar"
ranlib = "$PREFIX/bin/x86_64-prismos-ranlib"
linker = "$PREFIX/bin/x86_64-prismos-gcc"
crt-static = true
TOML
}

# ---- stage: build ----------------------------------------------------------
# Stage 1 compiler (bootstrapped by a downloaded beta/stable rustc, which
# x.py fetches itself) + std for the PrismOS target.
do_build() {
        [ -f "$WORK/config.toml" ] || do_configure
        cd "$SRC/rustc-$RUST_VER-src"
        say build "x.py build --stage 1 compiler + library/std for $TARGET (long)"
        # bootstrap's sanity check asks the downloaded stage0 rustc whether the
        # target exists; only our patched stage1 knows x86_64-unknown-prismos.
        BOOTSTRAP_SKIP_TARGET_SANITY=1 \
        python3 x.py --config "$WORK/config.toml" build \
                --stage 1 compiler/rustc library/std \
                --target "x86_64-unknown-linux-gnu,$TARGET" \
                -j "$JOBS"
}

# ---- stage: stage ----------------------------------------------------------
# Assemble a relocatable toolchain: rustc/rustdoc-less sysroot containing
# the host libs and the PrismOS std, ready for
#   RUSTC=build/rustc-out/bin/rustc  rustc --target x86_64-unknown-prismos
do_stage() {
        [ -d "$WORK/build/x86_64-unknown-linux-gnu/stage1" ] || do_build
        B=$WORK/build/x86_64-unknown-linux-gnu
        rm -rf "$OUT"
        mkdir -p "$OUT"
        # the stage1 sysroot: bin/rustc, the compiler's own libs, and (when
        # bootstrap installed it there) rustlib/<target>/lib with std
        cp -a "$B/stage1/." "$OUT/"
        TLIB=$OUT/lib/rustlib/$TARGET/lib
        if ! ls "$TLIB"/libstd-*.rlib >/dev/null 2>&1; then
                # otherwise take the std build's deps directory, wherever
                # bootstrap put it (profile "dist" in 1.100)
                deps=$(find "$B/stage1-std/$TARGET" -type d -name deps 2>/dev/null | head -1)
                [ -n "$deps" ] || { echo "ports/rustc: no std build for $TARGET under $B/stage1-std" >&2; exit 1; }
                mkdir -p "$TLIB"
                cp -a "$deps/." "$TLIB/"
        fi
        ls "$TLIB"/libstd-*.rlib >/dev/null 2>&1 \
                || { echo "ports/rustc: libstd rlib missing in $TLIB" >&2; exit 1; }
        # the linker: PrismOS links static-PIE against libc.a, not like Linux
        cp "$REPO/usr/ports/rustc/prism-rustc-ld" "$OUT/bin/prism-rustc-ld"
        chmod +x "$OUT/bin/prism-rustc-ld"
        say stage "$OUT: $(ls "$OUT" | tr '\n' ' ')"
        say stage "try: $OUT/bin/rustc --target $TARGET -C linker=$OUT/bin/prism-rustc-ld hello.rs"
}

case "$STAGE" in
all)       do_fetch; do_patch; do_configure; do_build; do_stage ;;
fetch)     do_fetch ;;
patch)     do_patch ;;
configure) do_configure ;;
build)     do_build ;;
stage)     do_stage ;;
*) echo "ports/rustc: unknown stage '$STAGE' (list: fetch patch configure build stage)" >&2; exit 2 ;;
esac