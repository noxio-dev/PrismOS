#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# The OpenSSL port: OpenSSL 3.5 LTS -- libcrypto (and libssl, which the
# same build produces for free) -- cross-built for x86_64-prismos as STATIC
# archives and installed into the port's own sysroot, build/openssl-out/
# sysroot.  Nothing of it ships in the image: its only consumer is the
# OpenSSH port (usr/ports/openssh), which welds libcrypto.a into each of its
# static PIEs the way ports/userland welds gnulib.  The apps (the
# `openssl` command line tool) are off: no program of the image uses them,
# and the 4 MiB loader cap is spent on the binaries that matter.
#
# Same recipe as ports/userland: configured and compiled through `prism-cc`
# (do_prog compile discipline: freestanding PIE objects against the mlibc
# sysroot), archived with the cross ar.  OpenSSL's Configure is not
# autoconf and has no PrismOS target, so the generic linux-x86_64 one is
# used with every feature that needs something the kernel has not got
# switched off:
#
#   no-asm no-threads no-dso no-async no-afalgeng no-ktls no-secure-memory
#   no-engine no-module no-legacy no-autoload-config no-comp no-apps ...
#
# and the entropy taken from /dev/urandom (--with-rand-seed=devrandom): the
# "os" seed source would look for the Linux getrandom(2) via syscall(2) and
# the macros of a Linux compiler, neither of which PrismOS has.
#
# The algorithm set is trimmed to what OpenSSH 10.6 uses and what OpenSSL's
# libssl does not need to link: no DSA, the legacy block ciphers, the
# Chinese national suites, the dead digests, CMS/OCSP/TS/CT, DTLS/QUIC/CMP,
# SRP/PSK/GOST, scrypt/argon2 ... and the post-quantum providers (OpenSSH's
# mlkem768x25519 comes from its own code, not libcrypto's).  What stays:
# RSA, ECDSA, ECDH, X25519/Ed25519, DH, AES (CBC/CTR/GCM/CCM/XTS), 3DES
# (OpenSSH still lists it), SHA-1/2/3, MD5 (hmac-md5 in OpenSSH's list),
# HMAC, PBKDF2/HKDF, X.509 and PEM/DER (OpenSSH key files and certs).
#
# Usage:
#   sh usr/ports/openssl/build.sh                 # every stage
#   sh usr/ports/openssl/build.sh stage <name>    # one stage (fetch cc build
#                                             #   stage verify)
#   sh usr/ports/openssl/build.sh list
#
# Environment / flags:
#   --prefix <dir>    toolchain prefix (default build/toolchain/usr)
#   --src <dir>       sources directory (default build/toolchain-src)
#   --jobs <n>        parallel jobs (default nproc, capped at 8)
#   OPENSSL_VER       default 3.5.10
#   OPENSSL_SHA256    the tarball's checksum (pinned for the default version;
#                     set it yourself when you change OPENSSL_VER)
#   OPENSSL_URL       default the openssl/openssl GitHub release
#
# Requirements: whatever `make mlibc` already needed (the toolchain prefix
# with the mlibc sysroot), the host's perl (OpenSSL's Configure and its
# generated headers), curl, tar and sha256sum.
set -e

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
PREFIX=$REPO/build/toolchain/usr
SYSROOT=$PREFIX/x86_64-prismos
SRC=$REPO/build/toolchain-src
WORK=$REPO/build/openssl-native
OUT=$REPO/build/openssl-out
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8
OPENSSL_VER=${OPENSSL_VER:-3.5.10}
OPENSSL_URL=${OPENSSL_URL:-https://github.com/openssl/openssl/releases/download/openssl-$OPENSSL_VER/openssl-$OPENSSL_VER.tar.gz}
if [ "$OPENSSL_VER" = 3.5.10 ]; then
        OPENSSL_SHA256=${OPENSSL_SHA256:-809c73022dfbda5dc7c6c6908cb838d59cbbace61c02f4e6b5cbf0b3c456ca03}
else
        OPENSSL_SHA256=${OPENSSL_SHA256:-}
fi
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

say() { printf '[openssl/%s] %s\n' "$1" "$2"; }

TARBALL=openssl-$OPENSSL_VER.tar.gz
SRCDIR=$SRC/openssl-$OPENSSL_VER

[ -x "$PREFIX/bin/x86_64-prismos-gcc" ] || {
        echo "usr/ports/openssl: no toolchain in $PREFIX -- run \`make mlibc\` first" >&2
        exit 1
}
[ -f "$SYSROOT/usr/lib/libc.a" ] || {
        echo "usr/ports/openssl: no libc.a in the sysroot -- run \`make mlibc\` first" >&2
        exit 1
}
command -v perl >/dev/null 2>&1 || {
        echo "usr/ports/openssl: perl is needed on the host (OpenSSL's Configure)" >&2
        exit 1
}

# ---- stage: fetch -------------------------------------------------------------
# The tarball is checked against its pinned SHA-256 before it is unpacked: a
# crypto library is the one thing worth refusing to build from an archive
# nobody verified.  --fail so an HTTP error page is never saved under the
# tarball's name, a failed attempt drops its .part.
sha_ok() { # file
        [ -z "$OPENSSL_SHA256" ] && {
                echo "usr/ports/openssl: no OPENSSL_SHA256 for version $OPENSSL_VER -- set it" >&2
                return 1
        }
        [ "$(sha256sum "$1" | cut -d' ' -f1)" = "$OPENSSL_SHA256" ]
}

do_fetch() {
        mkdir -p "$SRC"
        cd "$SRC"
        if [ -f "$TARBALL" ] && ! sha_ok "$TARBALL"; then
                say fetch "$TARBALL: checksum mismatch, refetching"
                rm -f "$TARBALL"
        fi
        if [ ! -f "$TARBALL" ]; then
                say fetch "$TARBALL"
                got=
                for resume in "-C -" "" ""; do
                        if curl -sS -fL --retry 3 $resume -o "$TARBALL.part" "$OPENSSL_URL" \
                                && sha_ok "$TARBALL.part"; then
                                mv "$TARBALL.part" "$TARBALL"
                                got=1
                                break
                        fi
                        rm -f "$TARBALL.part"
                        sleep 2
                done
                [ -n "$got" ] || {
                        echo "usr/ports/openssl: $TARBALL: the download failed or its SHA-256 is not $OPENSSL_SHA256" >&2
                        exit 1
                }
        fi
        if [ ! -d "$SRCDIR" ]; then
                say fetch "extracting $TARBALL"
                tar xf "$TARBALL"
        fi
        say fetch "source ready ($SRCDIR)"
}

# ---- stage: cc ----------------------------------------------------------------
# prism-cc: the same driver as ports/userland / ports/binutils (a compile is
# x86_64-prismos-gcc with the do_prog flags, a link is the static-PIE
# sandwich).  OpenSSL's own build only ever compiles (-c) and archives with
# no-apps, but Configure asks the compiler for its version (the -v / --version
# pass-through below) and the driver is the one CC every port uses.
do_cc() {
        mkdir -p "$WORK"
        cat > "$WORK/prism-cc" <<'EOF'
#!/bin/sh
# prism-cc -- the compiler driver of the OpenSSL port (generated by
# usr/ports/openssl/build.sh): Configure and make talk to it as CC, and it
# answers with PrismOS objects.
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
        out= objs= archives= libs= ldirs= srcs= tmpobjs= cppflags= shared=0 soname=
        while [ $# -gt 0 ]; do
                case "$1" in
                -shared)    shared=1; shift ;;
                -Wl,-soname,*) soname="${1#-Wl,-soname,}"; shift ;;
                -o)         out=$2; shift 2 ;;
                --version|-v|-V|-qversion|-dumpversion|-dumpmachine|-print-*)
                            exec "$CCRAW" "$@" ;;
                # -I / -D / -U belong to the compile half of a one-command
                # compile-and-link (configure's probes hand the driver a
                # conftest.c and an -I); the rest is dropped as before.
                -I|-D|-U)   cppflags="$cppflags $1$2"; shift 2 ;;
                -I*|-D*|-U*) cppflags="$cppflags $1"; shift ;;
                -g*|-O*|-f*|-W*|-m*|-pedantic*|-std*|-c|-pedantic)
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
                                -isystem "$SYSROOT/usr/include" $cppflags -c "$f" -o "$o"; then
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
                m|c|pthread|rt|dl|util|resolv) continue ;;  # inside mlibc's libc.a
                esac
                found=
                for d in $ldirs; do
                        if [ -f "$d/lib$l.a" ]; then found="$d/lib$l.a"; break; fi
                done
                [ -n "$found" ] || { echo "prism-cc: cannot resolve -l$l" >&2; exit 1; }
                resolved="$resolved $found"
        done

        # -z muldefs: a package's own getopt / optind / optarg against libc.a's.
        if [ "$shared" = 1 ]; then
                "$LD" -m elf_x86_64 -shared ${soname:+-soname "$soname"} \
                        -z max-page-size=4096 -z noexecstack -z muldefs \
                        -o "$out" \
                        "$SYSROOT/usr/lib/crti.o" "$CRTBEGIN" \
                        $objs $archives $resolved "$LIBGCC" \
                        "$CRTEND" "$SYSROOT/usr/lib/crtn.o"
        else
                "$LD" -m elf_x86_64 -pie --no-dynamic-linker -z separate-code \
                        -z max-page-size=4096 -z noexecstack -z norelro -z muldefs -e _start \
                        -o "$out" \
                        "$SYSROOT/usr/lib/Scrt1.o" "$SYSROOT/usr/lib/crti.o" \
                        "$CRTBEGIN" \
                        $objs \
                        --start-group "$SYSROOT/usr/lib/libc.a" \
                        $archives $resolved "$LIBGCC" --end-group \
                        "$CRTEND" "$SYSROOT/usr/lib/crtn.o"
        fi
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

# ---- stage: build -------------------------------------------------------------
# Configure out of tree (OpenSSL supports it) and build the two archives
# only: `build_libs` is libcrypto.a + libssl.a, no apps, no tests, no docs.
# The feature list is the one in the header comment; -Os plus
# -ffunction-sections / -fdata-sections let OpenSSH's --gc-sections link
# drop what it does not call (the 4 MiB loader cap is real: a static sshd is
# about 3 MiB with this set and more than 5 MiB without the trimming).
OPENSSL_OPTS="no-shared no-asm no-threads no-dso no-async no-afalgeng no-ktls
 no-secure-memory no-engine no-comp no-legacy no-module no-docs no-tests
 no-apps no-fips no-autoload-config
 no-dsa no-rc2 no-rc4 no-rc5 no-idea no-seed no-cast no-bf no-camellia no-aria
 no-sm2 no-sm3 no-sm4 no-md2 no-md4 no-mdc2 no-whirlpool no-rmd160 no-blake2
 no-cmac no-siphash no-ocsp no-cms no-ts no-srp no-psk no-ct no-rfc3779
 no-sctp no-dtls no-gost no-scrypt no-argon2 no-http no-cmp no-quic
 no-ssl-trace no-nextprotoneg no-ec2m no-poly1305 no-chacha
 no-ml-kem no-ml-dsa no-slh-dsa no-ocb no-siv"

do_build() {
        [ -d "$SRCDIR" ] || do_fetch
        do_cc   # always regenerated: the driver is part of this script
        rm -rf "$WORK/build"
        mkdir -p "$WORK/build"
        cd "$WORK/build"
        say build "Configure linux-x86_64 (cross: prism-cc, static, trimmed)"
        # shellcheck disable=SC2086
        env CC="$WORK/prism-cc" \
            AR="$PREFIX/bin/x86_64-prismos-ar" \
            RANLIB="$PREFIX/bin/x86_64-prismos-ranlib" \
        perl "$SRCDIR/Configure" linux-x86_64 \
                --prefix=/usr --openssldir=/etc/ssl --libdir=lib \
                --with-rand-seed=devrandom \
                $OPENSSL_OPTS \
                -Os -ffunction-sections -fdata-sections \
                > "$WORK/configure.log" 2>&1 \
                || { tail -30 "$WORK/configure.log"; exit 1; }
        say build "make -j$JOBS build_libs"
        make -j"$JOBS" build_libs > "$WORK/build.log" 2>&1 \
                || { tail -40 "$WORK/build.log"; exit 1; }
        [ -f "$WORK/build/libcrypto.a" ] || {
                echo "usr/ports/openssl: libcrypto.a missing" >&2
                exit 1
        }
        say build "libcrypto.a $(wc -c < "$WORK/build/libcrypto.a") bytes"
}

# ---- stage: stage -------------------------------------------------------------
# Layout of build/openssl-out/sysroot (a DESTDIR of install_dev):
#   usr/include/openssl/*.h
#   usr/lib/libcrypto.a  libssl.a  pkgconfig/*.pc
# The OpenSSH port points --with-ssl-dir at $OUT/sysroot/usr.
do_stage() {
        [ -f "$WORK/build/libcrypto.a" ] || do_build
        rm -rf "$OUT/sysroot"
        mkdir -p "$OUT/sysroot"
        say stage "make install_dev -> $OUT/sysroot"
        ( cd "$WORK/build" \
          && make install_dev DESTDIR="$OUT/sysroot" > "$WORK/install.log" 2>&1 ) \
                || { tail -30 "$WORK/install.log"; exit 1; }
        say stage "$(ls "$OUT/sysroot/usr/lib" | tr '\n' ' ')"
}

# ---- stage: verify ------------------------------------------------------------
# libcrypto.a has no ELF image to run through the loader's checks (it is an
# archive), so the check is: it is an archive of x86_64 objects, the headers
# are in place, and the entry points OpenSSH is going to call are in it.
do_verify() {
        [ -f "$OUT/sysroot/usr/lib/libcrypto.a" ] || do_stage
        a=$OUT/sysroot/usr/lib/libcrypto.a
        [ -f "$OUT/sysroot/usr/include/openssl/evp.h" ] || {
                echo "usr/ports/openssl: usr/include/openssl/evp.h missing" >&2
                exit 1
        }
        syms=$("$PREFIX/bin/x86_64-prismos-nm" --defined-only "$a" 2>/dev/null | awk '$2 ~ /^[TRD]$/ {print $3}')
        for s in EVP_CIPHER_CTX_new EVP_DigestInit_ex EVP_PKEY_new RSA_new \
                 EC_KEY_new_by_curve_name ECDSA_do_sign HMAC_Init_ex \
                 EVP_aes_128_ctr EVP_aes_256_gcm RAND_bytes BN_new \
                 BN_mod_exp EVP_sha256 EVP_sha512 DH_new; do
                echo "$syms" | grep -qx "$s" || {
                        echo "usr/ports/openssl: $s is not defined in libcrypto.a" >&2
                        exit 1
                }
        done
        # no-dso: nothing of the archive may reference the dynamic loader
        # API -- a static sshd has no use for it and the image's ld.so is
        # not what a static PIE is linked against.
        und=$("$PREFIX/bin/x86_64-prismos-nm" -u "$a" 2>/dev/null | awk '$1=="U"{print $2}' | sort -u)
        for s in dlopen dlsym; do
                echo "$und" | grep -qx "$s" && {
                        echo "usr/ports/openssl: libcrypto.a references $s" >&2
                        exit 1
                }
        done
        say verify "libcrypto.a ok ($(echo "$syms" | wc -l) symbols)"
}

case "$STAGE" in
        all)    do_fetch; do_cc; do_build; do_stage; do_verify ;;
        fetch)  do_fetch ;;
        cc)     do_cc ;;
        build)  do_build ;;
        stage)  do_stage ;;
        verify) do_verify ;;
        *) echo "unknown stage: $STAGE (try: list)" >&2; exit 2 ;;
esac
