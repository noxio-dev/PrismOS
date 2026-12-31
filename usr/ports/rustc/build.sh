#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# The rustc port: Rust 1.100.1's compiler, taught a tier-3 target,
# x86_64-unknown-prismos, and the standard library built for it on mlibc.
# The compiler runs on the build host (a Linux x86_64 box) and produces
# PrismOS executables; rustc ON PrismOS is another job, see README.md.
#
# The compiler (and LLVM) is the expensive half, and is only built when it
# is missing or when the target's description changes.  The std stage builds
# the standard library alone, with the compiler already there: that is what
# an edit of overlay/libc_prismos_mod.rs or patch_std.py needs.
#
# Usage:
#   sh usr/ports/rustc/build.sh               # what is missing or out of date
#   sh usr/ports/rustc/build.sh stage <name>  # one stage
#   sh usr/ports/rustc/build.sh list
#
#   fetch, patch     sources (no compilation)
#   check            the libc module against mlibc's headers (seconds)
#   configure
#   compiler         LLVM + rustc + std (hours on a small machine)
#   std              std for PrismOS only (minutes); there, with its own cargo
#   stage            assemble build/rustc-out
#   test             compile rusttest/ into build/rustc-out/rusttest
#   llvm             LLVM's libraries for PrismOS, the first half of rustc ON
#                    PrismOS (hours; stopped, it resumes where it was)
#   rustc            rustc for PrismOS, one static program (after llvm; long);
#                    CHECK=1 only type-checks it
#   cargo            cargo for PrismOS (after rustc); CHECK=1 as well
#   llvmtest         a program on those libraries, build/llvm-prismos/llvmtest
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
STAGE1=$WORK/build/x86_64-unknown-linux-gnu/stage1
OUT=$REPO/build/rustc-out
HOST_LLVM=$WORK/build/x86_64-unknown-linux-gnu/llvm
LLVM_OBJ=$REPO/build/llvm-prismos
NATIVE=$REPO/build/rustc-prismos
KTARGET=x86_64-unknown-none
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
        list)     echo "fetch patch check configure compiler std stage test llvm llvmtest rustc cargo"; exit 0 ;;
        *) echo "usage: $0 [--prefix dir] [--src dir] [--jobs n] [stage <name>|list]" >&2; exit 2 ;;
        esac
done

PORT=$REPO/usr/ports/rustc
OVERLAY=$PORT/overlay
HOST=x86_64-unknown-linux-gnu
RUST_LD=$PORT/prism-rustc-ld
CARGO=$WORK/build/$HOST/stage0/bin/cargo
if [ "$(uname -s)" = PrismOS ]; then    # the llvm, rustc and cargo stages, with its own rustc
        HOST=$TARGET
        OUT=/usr
        RUST_LD=$PORT/rust-ld
        CARGO=/usr/bin/cargo
        HOST_LLVM=$LLVM_OBJ
fi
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

# Copy only when the content differs: cargo rebuilds what looks newer.
put() { cmp -s "$1" "$2" || { mkdir -p "$(dirname "$2")"; cp "$1" "$2"; }; }

# ---- stage: patch ----------------------------------------------------------
# Teach the compiler the target, and the vendored libc crate the OS.
# A stamp guards the compiler and Cargo edits; the libc module and std's cfg
# lists are brought up to date every time.
do_patch() {
        [ -f "$SRC/rustc-$RUST_VER-src/.prismos-patched" ] || [ -f "$SRC/rustc-$RUST_VER-src.tar.xz" ] || do_fetch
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

# The libc crate's PrismOS files and std's per-system lists.
do_patch_std() {
        L=$SRC/libc-$LIBC_VER
        put "$OVERLAY/libc_prismos_mod.rs" "$L/src/unix/prismos/mod.rs"
        put "$OVERLAY/libc_mlibc_mod.rs" "$L/src/new/mlibc/mod.rs"
        put "$OVERLAY/libc_mlibc_unistd.rs" "$L/src/new/mlibc/unistd.rs"
        python3 "$PORT/patch_std.py" "$SRC/rustc-$RUST_VER-src"
}

# ---- stage: check ----------------------------------------------------------
# Type-checks the libc crate with the PrismOS rustc, so it needs a compiler.
do_check() {
        [ -x "$OUT/bin/rustc" ] || { say check "no $OUT/bin/rustc yet, skipped"; return 0; }
        do_patch
        python3 "$PORT/check_abi.py" --libc "$SRC/libc-$LIBC_VER" \
                --rustc "$OUT/bin/rustc" --prefix "$PREFIX"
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

[target.$TARGET]
cc = "$PREFIX/bin/x86_64-prismos-gcc"
cxx = "$PREFIX/bin/x86_64-prismos-g++"
ar = "$PREFIX/bin/x86_64-prismos-ar"
ranlib = "$PREFIX/bin/x86_64-prismos-ranlib"
linker = "$PREFIX/bin/x86_64-prismos-gcc"
crt-static = true
TOML
}

# ---- stages: compiler, std --------------------------------------------------
# bootstrap's sanity check asks the downloaded stage0 rustc whether the target
# exists; only our patched stage1 knows x86_64-unknown-prismos.
xpy() {
        cd "$SRC/rustc-$RUST_VER-src"
        BOOTSTRAP_SKIP_TARGET_SANITY=1 \
        python3 x.py --config "$WORK/config.toml" build --stage 1 -j "$JOBS" "$@"
}

# Is there a stage1 compiler, built from the target description of today?
have_compiler() {
        SPEC=$SRC/rustc-$RUST_VER-src/compiler/rustc_target/src/spec
        [ -x "$STAGE1/bin/rustc" ] \
                && cmp -s "$OVERLAY/base_prismos.rs" "$SPEC/base/prismos.rs" \
                && cmp -s "$OVERLAY/x86_64_unknown_prismos.rs" "$SPEC/targets/x86_64_unknown_prismos.rs"
}

# Stage 1 compiler (bootstrapped by a downloaded rustc, which x.py fetches
# itself) + std for the host and for PrismOS.
do_compiler() {
        do_patch
        do_configure
        SPEC=$SRC/rustc-$RUST_VER-src/compiler/rustc_target/src/spec
        put "$OVERLAY/base_prismos.rs" "$SPEC/base/prismos.rs"
        put "$OVERLAY/x86_64_unknown_prismos.rs" "$SPEC/targets/x86_64_unknown_prismos.rs"
        say compiler "LLVM, rustc and std (long)"
        xpy compiler/rustc library/std --target "x86_64-unknown-linux-gnu,$TARGET"
}

# std for PrismOS alone.  --keep-stage 0: take the compiler that stage 0 built
# as it is, whatever bootstrap thinks of its age.
do_std() {
        have_compiler || {
                echo "ports/rustc: no compiler for today's target -- run the compiler stage" >&2
                exit 1
        }
        do_patch
        do_configure
        # In one go: every run starts from an empty sysroot.
        say std "std, proc_macro and test for $TARGET, core and alloc for $KTARGET, compiler kept"
        xpy --keep-stage 0 library --target "$TARGET,$KTARGET"
}

# The same on PrismOS, where x.py has no stage0 to download: its cargo and rustc,
# with the flags x.py gives them.  The rustc stage puts the result in dist.
do_native_std() {
        do_patch
        R=$SRC/rustc-$RUST_VER-src
        # the tree may come from another machine
        sed -i "s|^libc = { path = .*|libc = { path = \"$SRC/libc-$LIBC_VER\" }|" "$R/library/Cargo.toml"
        rm -rf "$NATIVE/std"
        CROSS=$PREFIX/bin/x86_64-prismos    # for the C functions of compiler_builtins
        for t in "$TARGET" "$KTARGET"; do
                if [ "$t" = "$TARGET" ]; then
                        what="--manifest-path sysroot/Cargo.toml --features panic-unwind,backtrace,compiler-builtins-c"
                        flags=-Ctarget-feature=+crt-static
                else
                        what="-p alloc --manifest-path alloc/Cargo.toml --features compiler-builtins-mem,compiler-builtins-c"
                        flags=
                fi
                say std "$t"
                (cd "$R/library"
                 # shellcheck disable=SC2086  # a list of flags
                 env RUSTC="$OUT/bin/rustc" RUSTC_BOOTSTRAP=1 CARGO_HOME="$NATIVE/cargo-home" \
                        CARGO_TARGET_DIR="$NATIVE/std-target" CARGO_INCREMENTAL=0 \
                        CARGO_TARGET_X86_64_UNKNOWN_PRISMOS_LINKER="$RUST_LD" \
                        RUST_COMPILER_RT_ROOT="$R/src/llvm-project/compiler-rt" \
                        CC_x86_64_unknown_prismos="$CROSS-gcc" AR_x86_64_unknown_prismos="$CROSS-ar" \
                        CC_x86_64_unknown_none="$CROSS-gcc" AR_x86_64_unknown_none="$CROSS-ar" \
                        CARGO_PROFILE_DIST_DEBUG=0 CARGO_PROFILE_DIST_STRIP=false \
                        CARGO_PROFILE_DIST_DEBUG_ASSERTIONS=false CARGO_PROFILE_DIST_OVERFLOW_CHECKS=false \
                        __CARGO_DEFAULT_LIB_METADATA="stablestd$RUST_VER" CFG_RELEASE_CHANNEL=stable \
                        RUSTFLAGS="-Zforce-unstable-if-unmarked -Zunstable-options -Zannotate-moves -Zmacro-backtrace -Csplit-debuginfo=off -Zinline-mir -Zinline-mir-preserve-debug -Zmir_strip_debuginfo=locals-in-tiny-functions $flags" \
                        "$CARGO" build --offline --profile dist -Zembed-metadata=no \
                        --target "$t" -j "$JOBS" $what)
                mkdir -p "$NATIVE/std/$t/lib"
                # with their hash, not the copies next to build/
                find "$NATIVE/std-target/$t/dist/build" \( -name 'lib*-*.rlib' -o -name 'lib*-*.rmeta' \) \
                        -exec cp {} "$NATIVE/std/$t/lib/" \;
                ls "$NATIVE/std/$t/lib/"libcore-*.rlib >/dev/null
        done
        say std "$NATIVE/std"
}

# ---- stage: stage ----------------------------------------------------------
# Assemble a relocatable toolchain: rustc/rustdoc-less sysroot containing
# the host libs and the PrismOS std, ready for
#   RUSTC=build/rustc-out/bin/rustc  rustc --target x86_64-unknown-prismos
do_stage() {
        [ -d "$STAGE1" ] || { echo "ports/rustc: nothing built yet" >&2; exit 1; }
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
        # for cargo: cargo --config build/rustc-out/cargo.toml build --target ...
        cat > "$OUT/cargo.toml" <<TOML
[build]
rustc = "$OUT/bin/rustc"

[target.$TARGET]
linker = "$OUT/bin/prism-rustc-ld"
TOML
        say stage "$OUT is ready; next: sh usr/ports/rustc/build.sh stage test"
}

# ---- stage: test -----------------------------------------------------------
do_test() {
        "$OUT/bin/rustc" --target "$TARGET" --edition 2021 -O -C codegen-units=1 \
                -C strip=debuginfo -C linker="$OUT/bin/prism-rustc-ld" \
                -o "$OUT/rusttest" "$PORT/rusttest/rusttest.rs"
        say test "$OUT/rusttest: copy it to PrismOS and run it"
}

# ---- stage: llvm -----------------------------------------------------------
# The LLVM rustc links, as static libraries for PrismOS: x86 only, no tools,
# and only the components compiler/rustc_llvm/build.rs asks for.  tblgen and
# llvm-config are the host's, from the compiler stage.  The sources stay
# untouched (the host's LLVM is built from them too): LLVM already knows
# Managarm, another mlibc system, and what it does there (/proc/self/exe,
# endian.h, statfs) is right for PrismOS -- hence -D__managarm__.
FLAGS="-D__managarm__ -fPIC -ffunction-sections -fdata-sections -w"

# llvm-config names no library before all of them are built, but then says which
# are missing, in the reverse of the link order: all of them, for a copy of it
# that is alone in its directory
llvm_libs() {
        lone=$LLVM_OBJ/lone-llvm-config
        rm -rf "$lone"
        mkdir -p "$lone/bin"
        cp "$HOST_LLVM/bin/llvm-config" "$lone/bin/"
        "$lone/bin/llvm-config" --link-static --libnames x86 ipo bitreader \
                bitwriter linker asmparser lto coverage instrumentation 2>&1 \
                | sed -n 's/.*lib\(LLVM[A-Za-z0-9]*\)\.a$/\1/p' | sed '1!G;h;$!d'  # last one first
        rm -rf "$lone"
}

do_llvm() {
        mkdir -p "$LLVM_OBJ"
        # PrismOS compiles its own tblgen and llvm-config; a cross build takes the host's
        if [ "$HOST" = "$TARGET" ]; then
                system= host_tools=
                # cmake stops when config.guess knows no such system, whatever it is told
                guess=$SRC/rustc-$RUST_VER-src/src/llvm-project/llvm/cmake/config.guess
                grep -q PrismOS "$guess" || sed -i \
                        '/^case "${UNAME_MACHINE}:${UNAME_SYSTEM}:/a\    *:PrismOS:*:*) echo '"$TARGET"'; exit ;;' "$guess"
                grep -q PrismOS "$guess" || { echo "ports/rustc: LLVM's config.guess has changed" >&2; exit 1; }
        else
                [ -x "$HOST_LLVM/bin/llvm-tblgen" ] || {
                        echo "ports/rustc: no host LLVM -- run the compiler stage first" >&2
                        exit 1
                }
                system='set(CMAKE_SYSTEM_NAME PrismOS)
set(CMAKE_SYSTEM_PROCESSOR x86_64)'
                host_tools="-DLLVM_TABLEGEN=$HOST_LLVM/bin/llvm-tblgen
                        -DLLVM_NATIVE_TOOL_DIR=$HOST_LLVM/build/bin
                        -DLLVM_CONFIG_PATH=$HOST_LLVM/bin/llvm-config"
        fi
        cat > "$LLVM_OBJ/toolchain.cmake.new" <<CMAKE
# generated by usr/ports/rustc/build.sh -- do not edit
$system
list(APPEND CMAKE_MODULE_PATH "$REPO/usr/ports/cmake")
set(CMAKE_C_COMPILER $PREFIX/bin/x86_64-prismos-gcc)
set(CMAKE_CXX_COMPILER $PREFIX/bin/x86_64-prismos-g++)
set(CMAKE_AR $PREFIX/bin/x86_64-prismos-ar CACHE FILEPATH "")
set(CMAKE_RANLIB $PREFIX/bin/x86_64-prismos-ranlib CACHE FILEPATH "")
# cmake's checks link against libc.a, like the program will
set(CMAKE_EXE_LINKER_FLAGS_INIT -static)
set(CMAKE_FIND_ROOT_PATH $SYSROOT)
set(CMAKE_FIND_ROOT_PATH_MODE_PROGRAM NEVER)
set(CMAKE_FIND_ROOT_PATH_MODE_LIBRARY ONLY)
set(CMAKE_FIND_ROOT_PATH_MODE_INCLUDE ONLY)
set(CMAKE_FIND_ROOT_PATH_MODE_PACKAGE ONLY)
CMAKE
        # written only when it changes: ninja configures again after it
        put "$LLVM_OBJ/toolchain.cmake.new" "$LLVM_OBJ/toolchain.cmake"
        if [ ! -f "$LLVM_OBJ/build.ninja" ]; then
                say llvm "configure"
                # shellcheck disable=SC2086  # a list of flags
                cmake -G Ninja -S "$SRC/rustc-$RUST_VER-src/src/llvm-project/llvm" -B "$LLVM_OBJ" \
                        -DCMAKE_TOOLCHAIN_FILE="$LLVM_OBJ/toolchain.cmake" \
                        -DCMAKE_BUILD_TYPE=Release \
                        -DCMAKE_C_FLAGS="$FLAGS" -DCMAKE_CXX_FLAGS="$FLAGS" \
                        -DCMAKE_C_FLAGS_RELEASE="-O2 -DNDEBUG" \
                        -DCMAKE_CXX_FLAGS_RELEASE="-O2 -DNDEBUG" \
                        -DLLVM_TARGETS_TO_BUILD=X86 -DLLVM_TARGET_ARCH=x86_64 \
                        -DLLVM_HOST_TRIPLE="$TARGET" -DLLVM_DEFAULT_TARGET_TRIPLE="$TARGET" \
                        -DLLVM_VERSION_SUFFIX="-rust-$RUST_VER-stable" \
                        $host_tools \
                        -DLLVM_APPEND_VC_REV=OFF \
                        -DLLVM_BUILD_TOOLS=OFF -DLLVM_BUILD_UTILS=OFF \
                        -DLLVM_INCLUDE_TESTS=OFF -DLLVM_INCLUDE_EXAMPLES=OFF \
                        -DLLVM_INCLUDE_DOCS=OFF -DLLVM_INCLUDE_BENCHMARKS=OFF \
                        -DLLVM_ENABLE_ASSERTIONS=OFF -DLLVM_UNREACHABLE_OPTIMIZE=OFF \
                        -DLLVM_ENABLE_PLUGINS=OFF -DLLVM_ENABLE_BINDINGS=OFF \
                        -DLLVM_ENABLE_LIBEDIT=OFF -DLLVM_ENABLE_LIBXML2=OFF \
                        -DLLVM_ENABLE_ZLIB=OFF -DLLVM_ENABLE_ZSTD=OFF \
                        -DLLVM_ENABLE_Z3_SOLVER=OFF -DLLVM_ENABLE_LIBPFM=OFF \
                        -DLLVM_ENABLE_ONDISK_CAS=OFF -DLLVM_ENABLE_WARNINGS=OFF
        fi
        [ "$HOST" != "$TARGET" ] || ninja -C "$LLVM_OBJ" -j "$JOBS" llvm-config
        libs=$(llvm_libs)
        # without a name, ninja would build all of LLVM
        [ -n "$libs" ] || { echo "ports/rustc: llvm-config names no library" >&2; exit 1; }
        say llvm "$(echo $libs | wc -w) libraries, $JOBS at a time (long)"
        # shellcheck disable=SC2086  # a list of targets
        ninja -C "$LLVM_OBJ" -j "$JOBS" -k 20 ${LLVM_TARGETS:-$libs}
        [ -z "$LLVM_TARGETS" ] || return 0
        # rustc's build script runs it on PrismOS, whose gcc links it as is; the
        # cross gcc's -static is not the static PIE that the kernel loads
        ninja -C "$LLVM_OBJ" llvm-config
        [ "$HOST" = "$TARGET" ] || PRISM_PREFIX=$PREFIX python3 "$PORT/prism-rustc-ld" -Wl,--strip-all \
                -o "$LLVM_OBJ/bin/llvm-config" "$LLVM_OBJ/tools/llvm-config/CMakeFiles/llvm-config.dir/llvm-config.cpp.o" \
                -L "$LLVM_OBJ/lib" -lLLVMTargetParser -lLLVMSupport -lLLVMDemangle \
                -L "$(dirname "$("$PREFIX/bin/x86_64-prismos-g++" -print-file-name=libstdc++.a)")" -lstdc++ -lgcc_eh
}

do_llvmtest() {
        O=$LLVM_OBJ/llvmtest
        # shellcheck disable=SC2086  # flags and lists
        "$PREFIX/bin/x86_64-prismos-g++" -std=c++17 -O1 -fno-rtti $FLAGS -c -o "$O.o" \
                -I"$SRC/rustc-$RUST_VER-src/src/llvm-project/llvm/include" \
                -I"$LLVM_OBJ/include" "$PORT/llvmtest/llvmtest.cpp"
        # shellcheck disable=SC2046
        PRISM_PREFIX=$PREFIX python3 "$PORT/prism-rustc-ld" -Wl,--strip-debug -o "$O" "$O.o" \
                -L "$LLVM_OBJ/lib" $(llvm_libs | tr ' ' '\n' | sed 's/^/-l/') \
                -L "$(dirname "$("$PREFIX/bin/x86_64-prismos-g++" -print-file-name=libstdc++.a)")" \
                -lstdc++ -lgcc_eh
        say llvmtest "$O; run it on PrismOS with \`make llvmtest\`"
}

# the host's cargo, building for PrismOS in the current directory
native_cargo() {
        CROSS=$PREFIX/bin/x86_64-prismos
        # shellcheck disable=SC2086
        env RUSTC="$OUT/bin/rustc" RUSTC_BOOTSTRAP=1 CARGO_HOME="$NATIVE/cargo-home" \
                CARGO_TARGET_X86_64_UNKNOWN_PRISMOS_LINKER="$RUST_LD" \
                PRISM_PREFIX="$PREFIX" \
                CC_x86_64_unknown_prismos="$CROSS-gcc" CXX_x86_64_unknown_prismos="$CROSS-g++" \
                AR_x86_64_unknown_prismos="$CROSS-ar" \
                "$CARGO" \
                "$([ -n "$CHECK" ] && echo check || echo build)" --offline --release \
                --target "$TARGET" -j "$JOBS" $CARGO_ARGS "$@"
}

# ---- stage: cargo ----------------------------------------------------------
# cargo for PrismOS, whole: its C libraries come with their crates, OpenSSL
# is the openssl port's.
do_cargo() {
        SSL=$REPO/build/openssl-out/sysroot/usr
        ls "$OUT/lib/rustlib/$HOST"/lib/libproc_macro-*.rlib >/dev/null 2>&1 || {
                echo "ports/rustc: needs the rustc stage first" >&2
                exit 1
        }
        [ -f "$SSL/lib/libssl.a" ] || { echo "ports/rustc: needs the openssl port" >&2; exit 1; }
        python3 -B "$PORT/patch_cargo.py" "$SRC/rustc-$RUST_VER-src" "$SRC/libc-$LIBC_VER" \
                "$PORT" "$NATIVE/cargo-src"
        cd "$NATIVE/cargo-src"
        # shellcheck disable=SC2086
        CARGO_TARGET_DIR="$NATIVE/cargo-target" \
        CARGO_TARGET_X86_64_UNKNOWN_PRISMOS_RUSTFLAGS="-Ctarget-feature=+crt-static" \
        CFLAGS_x86_64_unknown_prismos="-w -ffunction-sections -fdata-sections" \
        X86_64_UNKNOWN_PRISMOS_OPENSSL_DIR="$SSL" OPENSSL_STATIC=1 LIBZ_SYS_STATIC=1 \
        CFG_RELEASE="$RUST_VER" CFG_RELEASE_CHANNEL=stable \
                native_cargo ${CARGO_PACKAGES:--p cargo --bin cargo --features vendored-libgit2,curl/static-curl}
        [ -z "$CARGO_PACKAGES$CHECK" ] || return 0
        mkdir -p "$NATIVE/dist/usr/bin"
        "$PREFIX/bin/x86_64-prismos-strip" -o "$NATIVE/dist/usr/bin/cargo" \
                "$NATIVE/cargo-target/$TARGET/release/cargo"
        say cargo "$(du -h "$NATIVE/dist/usr/bin/cargo" | cut -f1)"
}

# ---- stage: rustc ----------------------------------------------------------
# The compiler that runs on PrismOS, built by the host's stage1 with cargo
# alone: bootstrap would first judge that stage1 out of date.
do_rustc() {
        [ -x "$OUT/bin/rustc" ] && [ -f "$LLVM_OBJ/lib/libLLVMX86CodeGen.a" ] || {
                echo "ports/rustc: needs the stage and llvm stages first" >&2
                exit 1
        }
        do_patch
        # rustc's procedural macros and build scripts run on the host
        HSTD=lib/rustlib/$HOST/lib
        if ! ls "$OUT/$HSTD"/libproc_macro-*.rlib >/dev/null 2>&1; then
                do_configure
                say rustc "library/std for the host"
                (xpy --keep-stage 0 library --target x86_64-unknown-linux-gnu)
                mkdir -p "$OUT/$HSTD"
                cp -a "$STAGE1/$HSTD/." "$OUT/$HSTD/"
        fi
        R=$SRC/rustc-$RUST_VER-src
        python3 -B "$PORT/patch_rustc.py" "$R" "$SRC/libc-$LIBC_VER" "$PORT" "$NATIVE/src"
        # LLVM's configuration, answered by a program of the host
        cat > "$NATIVE/llvm-config.new" <<SH
#!/bin/sh
# generated by usr/ports/rustc/build.sh -- do not edit
case " \$* " in
*" --cxxflags "*) echo "-I$R/src/llvm-project/llvm/include -I$LLVM_OBJ/include -std=c++17 -fno-exceptions -fno-rtti $FLAGS" ;;
*" --ldflags "*)  echo "-L$LLVM_OBJ/lib" ;;
*) exec "$HOST_LLVM/bin/llvm-config" "\$@" ;;
esac
SH
        put "$NATIVE/llvm-config.new" "$NATIVE/llvm-config"
        chmod +x "$NATIVE/llvm-config"
        CROSS=$PREFIX/bin/x86_64-prismos
        # std carries the version of the rustc that built it; this one has to
        # call itself the same to accept it
        VERSION=$("$OUT/bin/rustc" --version | cut -d' ' -f2-)
        # rustc loads the procedural macros it compiles: a program on libc.so
        LINK=-Clink-arg=-dynamic
        cd "$NATIVE/src"
        # shellcheck disable=SC2086
        CARGO_TARGET_DIR="$NATIVE/target" \
        CARGO_TARGET_X86_64_UNKNOWN_PRISMOS_RUSTFLAGS="-Ctarget-feature=+crt-static -Zon-broken-pipe=kill $LINK" \
        LLVM_CONFIG="$NATIVE/llvm-config" LLVM_RUSTLLVM=1 LLVM_COMPILER_IS_GNU_LIKE=1 \
        LLVM_STATIC_STDCPP="$("$CROSS-g++" -print-file-name=libstdc++.a)" \
        CFG_RELEASE="$RUST_VER" CFG_RELEASE_CHANNEL=stable \
        CFG_VERSION="$VERSION" CFG_DISABLE_UNSTABLE_FEATURES=1 \
        CFG_COMPILER_HOST_TRIPLE="$TARGET" CFG_LIBDIR_RELATIVE=lib \
        REAL_LIBRARY_PATH_VAR=LD_LIBRARY_PATH REAL_LIBRARY_PATH="$LD_LIBRARY_PATH" \
        CFG_DEFAULT_CODEGEN_BACKEND=llvm RUSTC_INSTALL_BINDIR=bin \
                native_cargo ${CARGO_PACKAGES:--p rustc-main --features llvm}
        [ -z "$CARGO_PACKAGES$CHECK" ] || return 0

        # what goes on PrismOS's disk: rustc, its linker, std
        D=$NATIVE/dist/usr
        L=$D/lib/rustlib/$TARGET
        rm -rf "$D/lib/rustlib" "$D/bin/rustc" "$D/bin/rust-ld"
        mkdir -p "$D/bin" "$L/lib"
        "$CROSS-strip" -o "$D/bin/rustc" "$NATIVE/target/$TARGET/release/rustc-main"
        cp "$PORT/rust-ld" "$D/bin/"
        STD=$OUT/lib/rustlib
        [ ! -d "$NATIVE/std" ] || STD=$NATIVE/std       # the one PrismOS made
        cp "$STD/$TARGET/lib/"*.rlib "$STD/$TARGET/lib/"*.rmeta "$L/lib/"
        if [ -d "$STD/$KTARGET/lib" ]; then     # to build the kernel
                rm -rf "$D/lib/rustlib/$KTARGET"
                mkdir -p "$D/lib/rustlib/$KTARGET" "$NATIVE/dist/root/.cargo"
                # rustc would look for rust-lld
                cat > "$NATIVE/dist/root/.cargo/config.toml" <<TOML
[target.$KTARGET]
linker = "ld"
rustflags = ["-C", "linker-flavor=ld"]
TOML
                cp -r "$STD/$KTARGET/lib" "$D/lib/rustlib/$KTARGET/"
        fi
        printf '.section .init_array, "aw", @init_array\n.balign 8\n.quad _init\n.section .note.GNU-stack, "", @progbits\n' |
                "$CROSS-gcc" -x assembler -c -o "$L/init.o" -
        say rustc "$NATIVE/dist: $(du -sh "$NATIVE/dist" | cut -f1)"
}

case "$STAGE" in
all)
        do_fetch
        do_patch
        do_check
        if have_compiler; then do_std; else do_compiler; fi
        do_stage
        ;;
fetch)     do_fetch ;;
patch)     do_patch ;;
check)     do_check ;;
configure) do_configure ;;
compiler)  do_compiler ;;
std)       if [ "$HOST" = "$TARGET" ]; then do_native_std; else do_std; fi ;;
stage)     do_stage ;;
test)      do_test ;;
llvm)      do_llvm ;;
llvmtest)  do_llvmtest ;;
rustc)     do_rustc ;;
cargo)     do_cargo ;;
*) echo "ports/rustc: unknown stage '$STAGE' (see: $0 list)" >&2; exit 2 ;;
esac
