#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# The OpenSSH port: OpenSSH 10.6p2 (portable) on OpenSSL's libcrypto,
# cross-built for x86_64-prismos as STATIC PIEs -- the client side (ssh, scp,
# sftp, ssh-keygen, ssh-keyscan, ssh-agent, ssh-add) and the server side
# (sshd + its two re-exec'd halves sshd-session and sshd-auth, sftp-server).
#
# libcrypto comes from usr/ports/openssl (build/openssl-out/sysroot): the
# port runs that one first if it has not been built.  OpenSSH uses it for
# everything cryptographic that is not its own (RSA/ECDSA/Ed25519 keys,
# AES/3DES, SHA-1/2, HMAC, DH/ECDH, the RNG), which is the whole point of the
# `--with-ssl-dir` below; the post-quantum kex (mlkem768x25519) and
# chacha20-poly1305 are OpenSSH's own code and need nothing from it.
#
# Same recipe as usr/ports/userland: configured and compiled through
# `prism-cc` (freestanding PIE objects against the mlibc sysroot, a static
# link of the crt sandwich), stripped with the cross strip, verified
# (static PIE, no PT_INTERP, no DT_NEEDED, under the loader's 4 MiB cap).
#
# What the configuration leaves out, and why:
#   zlib        no zlib port yet: Compression is refused, the rest works
#   PAM, shadow, crypt()      the image has no /etc/shadow and mlibc has no
#               crypt(3): password logins are off, public keys only
#   utmp/wtmp/lastlog         no such files on the image
#   libedit (sftp line editing), selinux, kerberos, FIDO, PKCS#11, ldns
#   privsep sandbox           no seccomp/pledge here (--with-sandbox=no)
#
# Known kernel/libc gaps (see usr/ports/openssh/README.md): there is no
# chroot(2) and no pty yet.  The clients work; sshd serves `ssh host cmd`,
# scp and sftp, but a root sshd dies in its pre-auth chroot unless the
# opt-in patch is applied (OPENSSH_NO_CHROOT=1), and "ssh -t" gets no tty.
#
# Usage:
#   sh usr/ports/openssh/build.sh                 # every stage
#   sh usr/ports/openssh/build.sh stage <name>    # one stage (fetch cc
#                                                 #   build stage verify)
#   sh usr/ports/openssh/build.sh list
#
# Environment / flags:
#   --prefix <dir>        toolchain prefix (default build/toolchain/usr)
#   --src <dir>           sources directory (default build/openssh-src)
#   --jobs <n>            parallel jobs (default nproc, capped at 8)
#   OPENSSH_TAG           git tag, default V_10_6_P2
#   OPENSSH_COMMIT        the commit that tag must resolve to (pinned for the
#                         default tag; set it yourself when you change the tag)
#   OPENSSH_URL           default https://github.com/openssh/openssh-portable
#   OPENSSH_NO_CHROOT=1   apply patches/openssh-10.6p2-prismos-nochroot.patch
#                         (sshd keeps running when chroot(2) is ENOSYS; the
#                         pre-auth child is then NOT confined -- it still
#                         drops to the unprivileged `sshd` user)
#
# Requirements: what `make mlibc` needed, git, patch, make, sha256sum.
set -e

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
PREFIX=$REPO/build/toolchain/usr
SYSROOT=$PREFIX/x86_64-prismos
SRC=$REPO/build/openssh-src
WORK=$REPO/build/openssh-native
OUT=$REPO/build/openssh-out
SSLSYS=$REPO/build/openssl-out/sysroot
PORT=$REPO/usr/ports/openssh
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8
OPENSSH_TAG=${OPENSSH_TAG:-V_10_6_P2}
OPENSSH_URL=${OPENSSH_URL:-https://github.com/openssh/openssh-portable}
if [ "$OPENSSH_TAG" = V_10_6_P2 ]; then
        OPENSSH_COMMIT=${OPENSSH_COMMIT:-d449e662b6b8b8cb20e852d8084c269af1c5e8f1}
else
        OPENSSH_COMMIT=${OPENSSH_COMMIT:-}
fi
OPENSSH_NO_CHROOT=${OPENSSH_NO_CHROOT:-0}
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

say() { printf '[openssh/%s] %s\n' "$1" "$2"; }
die() { echo "usr/ports/openssh: $*" >&2; exit 1; }

# Client programs go to /usr/bin, sshd to /usr/sbin, the re-exec'd helpers
# to /usr/libexec (the paths sshd was configured with).
BIN_PROGS="ssh scp sftp ssh-keygen ssh-keyscan ssh-agent ssh-add"
SBIN_PROGS="sshd"
LIBEXEC_PROGS="sshd-session sshd-auth sftp-server"
ALL_PROGS="$BIN_PROGS $SBIN_PROGS $LIBEXEC_PROGS"

[ -x "$PREFIX/bin/x86_64-prismos-gcc" ] || die "no toolchain in $PREFIX -- run \`make mlibc\` first"
[ -f "$SYSROOT/usr/lib/libc.a" ] || die "no libc.a in the sysroot -- run \`make mlibc\` first"

SRCDIR=$SRC/openssh-portable-$OPENSSH_TAG

# ---- stage: fetch -------------------------------------------------------------
# A shallow clone of the release tag, the commit checked against the pinned
# one (a tag can be moved; a commit id cannot).  The GitHub archive URLs and
# the release tarball are not used: a git checkout carries the generated
# `configure`, and the commit pin is the integrity check.
do_fetch() {
        [ -n "$OPENSSH_COMMIT" ] || die "no OPENSSH_COMMIT for tag $OPENSSH_TAG -- set it"
        mkdir -p "$SRC"
        if [ -d "$SRCDIR/.git" ]; then
                [ "$(git -C "$SRCDIR" rev-parse HEAD)" = "$OPENSSH_COMMIT" ] || {
                        say fetch "$SRCDIR is not at $OPENSSH_COMMIT, refetching"
                        rm -rf "$SRCDIR"
                }
        fi
        if [ ! -d "$SRCDIR/.git" ]; then
                say fetch "$OPENSSH_URL @ $OPENSSH_TAG"
                rm -rf "$SRCDIR.part"
                git -c advice.detachedHead=false clone -q --depth 1 --branch "$OPENSSH_TAG" "$OPENSSH_URL" "$SRCDIR.part" \
                        || die "git clone of $OPENSSH_URL ($OPENSSH_TAG) failed"
                [ "$(git -C "$SRCDIR.part" rev-parse HEAD)" = "$OPENSSH_COMMIT" ] || {
                        got=$(git -C "$SRCDIR.part" rev-parse HEAD)
                        rm -rf "$SRCDIR.part"
                        die "tag $OPENSSH_TAG is commit $got, not the pinned $OPENSSH_COMMIT"
                }
                mv "$SRCDIR.part" "$SRCDIR"
        fi
        [ -f "$SRCDIR/configure" ] || die "$SRCDIR/configure missing"
        say fetch "source ready ($SRCDIR @ $(git -C "$SRCDIR" rev-parse --short HEAD))"
}

# ---- stage: cc ----------------------------------------------------------------
# prism-cc, as in usr/ports/userland, with one addition: the link passes
# --gc-sections to ld.  OpenSSH's Makefile asks for it as -Wl,--gc-sections,
# but the driver does not forward -W flags, so it is built in.  With the
# trimmed libcrypto (-ffunction-sections) it takes roughly a third off every
# binary, which is what keeps them under the loader's 4 MiB cap.
do_cc() {
        mkdir -p "$WORK"
        cat > "$WORK/prism-cc" <<'EOF'
#!/bin/sh
# prism-cc -- the compiler driver of the OpenSSH port (generated by
# usr/ports/openssh/build.sh): configure and make talk to it as CC, and it
# answers with PrismOS objects and static PIEs.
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
        out= objs= archives= libs= ldirs= srcs= tmpobjs= cppflags=
        while [ $# -gt 0 ]; do
                case "$1" in
                -o)         out=$2; shift 2 ;;
                --version|-v|-V|-qversion|-dumpversion|-dumpmachine|-print-*)
                            exec "$CCRAW" "$@" ;;
                # -I / -D / -U belong to the compile half of a one-command
                # compile-and-link (configure's probes hand the driver a
                # conftest.c and an -I to libcrypto); the rest is dropped
                # as before.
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
        "$LD" -m elf_x86_64 -pie --no-dynamic-linker --gc-sections \
                -z separate-code -z max-page-size=4096 -z noexecstack \
                -z norelro -z muldefs -e _start \
                -o "$out" \
                "$SYSROOT/usr/lib/Scrt1.o" "$SYSROOT/usr/lib/crti.o" \
                "$CRTBEGIN" \
                $objs \
                --start-group "$SYSROOT/usr/lib/libc.a" \
                $archives $resolved "$LIBGCC" --end-group \
                "$CRTEND" "$SYSROOT/usr/lib/crtn.o"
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
# Out-of-tree on a private copy of the checkout, so that the pristine clone
# stays reusable: config.sub learns the `prismos` system, the optional patch
# goes on, and every file's mtime is normalised -- git gives them all the
# checkout time, and the shipped `configure` refuses to be older than
# configure.ac / config.h.in (it would try to run autoconf).
do_build() {
        [ -d "$SRCDIR/.git" ] || do_fetch
        [ -f "$SSLSYS/usr/lib/libcrypto.a" ] || {
                say build "libcrypto.a missing: building usr/ports/openssl first"
                sh "$REPO/usr/ports/openssl/build.sh" --prefix "$PREFIX" --jobs "$JOBS"
        }
        do_cc   # always regenerated: the driver is part of this script

        rm -rf "$WORK/src" "$WORK/build"
        mkdir -p "$WORK/build"
        cp -a "$SRCDIR" "$WORK/src"
        rm -rf "$WORK/src/.git"
        sed -i 's/| serenity\*/| serenity* | prismos*/' "$WORK/src/config.sub"
        grep -q 'prismos\*' "$WORK/src/config.sub" \
                || die "config.sub has no serenity* case to extend -- port needs updating"

        if [ "$OPENSSH_NO_CHROOT" = 1 ]; then
                say build "applying the opt-in nochroot patch (pre-auth child NOT confined)"
                ( cd "$WORK/src" \
                  && patch -p1 < "$PORT/patches/openssh-10.6p2-prismos-nochroot.patch" >/dev/null ) \
                        || die "nochroot patch does not apply"
                NOCHROOT_CPP="-DPRISMOS_NO_CHROOT"
        else
                NOCHROOT_CPP=
        fi

        ( cd "$WORK/src" \
          && find . -type f -exec touch -d '2000-01-01 00:00:00' {} + \
          && touch config.h.in && sleep 1 && touch configure )

        cd "$WORK/build"
        say build "configure (host x86_64-prismos, libcrypto from $SSLSYS)"
        # ac_cv_*: crypt(3) is not in mlibc (password logins are off anyway);
        # the cross build cannot run the AC_RUN_IFELSE probes, configure's
        # cross-compile defaults apply.
        env CC="$WORK/prism-cc" \
            AR="$PREFIX/bin/x86_64-prismos-ar" \
            RANLIB="$PREFIX/bin/x86_64-prismos-ranlib" \
            CFLAGS="-Os -fPIE -ffunction-sections -fdata-sections" \
            CPPFLAGS="$NOCHROOT_CPP" \
        "$WORK/src/configure" \
                --build="$(sh "$REPO/usr/ports/toolchain/guess.sh" "$WORK/src/config.guess")" --host=x86_64-prismos \
                ac_cv_lib_crypt_crypt=no ac_cv_search_crypt=no ac_cv_func_crypt=no \
                --prefix=/usr --sbindir=/usr/sbin --libexecdir=/usr/libexec \
                --sysconfdir=/etc/ssh --with-pid-dir=/var/run \
                --with-privsep-path=/var/empty --with-privsep-user=sshd \
                --with-ssl-dir="$SSLSYS/usr" --without-openssl-header-check \
                --without-zlib --without-pam --without-shadow --without-libedit \
                --without-selinux --without-stackprotect --without-hardening \
                --without-rpath --with-sandbox=no \
                --disable-strip --disable-pkcs11 --disable-security-key \
                --disable-etc-default-login --disable-lastlog \
                --disable-utmp --disable-utmpx --disable-wtmp --disable-wtmpx \
                > "$WORK/configure.log" 2>&1 \
                || { tail -40 "$WORK/configure.log"; exit 1; }

        say build "make -j$JOBS $ALL_PROGS"
        # shellcheck disable=SC2086
        make -j"$JOBS" $ALL_PROGS \
                LDFLAGS="-static -L. -Lopenbsd-compat/ -L$SSLSYS/usr/lib" \
                > "$WORK/build.log" 2>&1 \
                || { tail -40 "$WORK/build.log"; exit 1; }
        for p in $ALL_PROGS; do
                [ -f "$WORK/build/$p" ] || die "$p was not built"
        done
        say build "built: $ALL_PROGS"
}

# ---- stage: stage -------------------------------------------------------------
# build/openssh-out/{bin,sbin,libexec}: stripped with the cross strip, ready
# for the root rule (mk/image.mk copies them into /usr/{bin,sbin,libexec}).
do_stage() {
        [ -f "$WORK/build/ssh" ] || do_build
        rm -rf "$OUT"
        mkdir -p "$OUT/bin" "$OUT/sbin" "$OUT/libexec"
        strip="$PREFIX/bin/x86_64-prismos-strip"
        for p in $BIN_PROGS;     do "$strip" --strip-all -o "$OUT/bin/$p"     "$WORK/build/$p"; done
        for p in $SBIN_PROGS;    do "$strip" --strip-all -o "$OUT/sbin/$p"    "$WORK/build/$p"; done
        for p in $LIBEXEC_PROGS; do "$strip" --strip-all -o "$OUT/libexec/$p" "$WORK/build/$p"; done
        chmod 755 "$OUT"/bin/* "$OUT"/sbin/* "$OUT"/libexec/*
        say stage "$OUT/{bin,sbin,libexec}"
}

# ---- stage: verify ------------------------------------------------------------
# Every program must be what the loader accepts: ET_DYN (a PIE), no
# PT_INTERP, no DT_NEEDED (static), and below the loader's 4 MiB cap on a
# whole file.
do_verify() {
        [ -f "$OUT/bin/ssh" ] || do_stage
        readelf="$PREFIX/bin/x86_64-prismos-readelf"
        [ -x "$readelf" ] || readelf=readelf
        cap=4194304
        for d in bin sbin libexec; do
                for f in "$OUT/$d"/*; do
                        n=$(basename "$f")
                        sz=$(wc -c < "$f")
                        [ "$sz" -lt "$cap" ] || die "$n is $sz bytes, over the 4 MiB cap"
                        hdr=$("$readelf" -h "$f" 2>/dev/null) || die "$n: not an ELF file"
                        echo "$hdr" | grep -q 'Type:.*DYN' || die "$n: not a PIE"
                        echo "$hdr" | grep -q 'X86-64' || die "$n: not x86-64"
                        "$readelf" -l "$f" 2>/dev/null | grep -q INTERP && die "$n: has a PT_INTERP (not static)"
                        "$readelf" -d "$f" 2>/dev/null | grep -q NEEDED && die "$n: has DT_NEEDED (not static)"
                        printf '  %-14s %8d bytes\n' "$n" "$sz"
                done
        done
        say verify "11 programs ok (static PIE, under 4 MiB)"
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
