#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# The bash port: GNU bash 5.3 on PrismOS, cross-built for x86_64-prismos
# and installed into the image as /usr/bin/bash -- the "real shell" the
# README's goal promised after BusyBox's ash opened the door.
#
# Bash cannot be split like nano: readline is part of the source tree and
# the shell is one program.  The port therefore welds the three layers
# into one static PIE, the same link tools/prism.py makes for every app:
#
#   bash           the shell proper (parse, expand, execute, jobs)
#   readline       bash's bundled line editor (lib/readline), built in
#   termcap        bash's bundled GNU termcap (lib/termcap), built in
#
# The termcap choice is deliberate: mlibc has no termcap / curses, and
# the port does not want a second curses build behind a shell.  Bash's
# configure would normally link -ltermcap / -ltinfo / -lncurses(w); with
# bash_cv_termcap_lib=gnutermcap it builds its own small termcap instead,
# and the only thing the image owes it is a database.  That database is
# generated here from ports/nano/prism.src -- the faithful description of
# what the console actually implements -- with the HOST tic's -C mode
# (terminfo -> termcap), and the Makefile's root rule lands it on
# /etc/termcap.  Without it bash still runs; readline just falls back to
# a dumb terminal and loses the line editor.
#
# The cross-compile cache answers (configure cannot run target programs):
#   bash_cv_wexitstatus_offset=8   mlibc's wait status is the Linux one
#                                  (exit code in bits 8..15); bash keeps
#                                  its own job table in that shape, and
#                                  the cross default 0 would make every
#                                  $? read 0
#   bash_cv_termcap_lib=gnutermcap the bundled termcap, see above
#   bash_cv_sys_named_pipes=missing the kernel has pipe(2), not mkfifo;
#                                  honest, bash falls back to /dev/fd
#                                  process substitution
#   bash_cv_job_control_missing=present  the compile probe already agrees
#                                  (terms, signals, waitpid are there)
#
# The build is out of tree (build/bash-native/obj) so the shared source
# cache stays pristine.  Bash builds its generated tables (mkbuiltins,
# mksignames, mksyntax) with CC_FOR_BUILD: those run on the HOST, so the
# host compiler needs -std=gnu17 -- GCC 16 defaults to C23 and rejects
# bashansi.h's `typedef unsigned char bool`.
#
# The deliverable is build/bash-out/bash, stripped by the cross strip
# under the kernel's 4 MiB whole-file read, plus build/bash-out/termcap.
# The Makefile's root rule copies the shell to /usr/bin/bash (the login
# shell stays ash: /usr/bin/sh is BusyBox's, scripts keep the shell they
# were tested with -- `bash` is there when you want it) and the termcap
# to /etc/termcap.
#
# Usage:
#   sh ports/bash/build.sh               # every stage, in order
#   sh ports/bash/build.sh stage <name>  # one stage
#   sh ports/bash/build.sh list
#
# Environment / flags:
#   --prefix <dir>    toolchain prefix (default build/toolchain/usr)
#   --src <dir>       sources directory (default build/toolchain-src,
#                     shared with the other ports: tarballs fetched once)
#   --jobs <n>        parallel jobs (default nproc, capped at 8)
#   BASH_VER          default 5.3
#   GNU               default https://mirrors.kernel.org/gnu
#
# Requirements: whatever `make mlibc` already needed (the toolchain prefix
# with the mlibc sysroot), the host's own cc (bash's build-time table
# generators), curl and tar; the host tic (ncurses-bin) for the termcap.
set -e

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
PREFIX=$REPO/build/toolchain/usr
SYSROOT=$PREFIX/x86_64-prismos
SRC=$REPO/build/toolchain-src
WORK=$REPO/build/bash-native
OUT=$REPO/build/bash-out
JOBS=$(nproc 2>/dev/null || echo 2)
[ "$JOBS" -gt 8 ] && JOBS=8
BASH_VER=${BASH_VER:-5.3}
GNU=${GNU:-https://mirrors.kernel.org/gnu}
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

say() { printf '[bash/%s] %s\n' "$1" "$2"; }

# fetch_tar file url [url ...] -- the first URL that yields a readable
# tarball wins.  --fail fails on HTTP errors instead of saving an error
# page under the tarball's name, -L follows the mirror's redirects, and
# `tar tf` (compression detected by tar itself) rejects anything that is
# not an archive, the resume included; a failed attempt drops the .part.
fetch_tar() { # file url [url ...]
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
        echo "ports/bash: $f: the download failed or is not a tarball" >&2
        exit 1
}

# The toolchain has to be there first: the driver compiles through
# x86_64-prismos-gcc and the sandwich links libc.a out of the sysroot.
[ -x "$PREFIX/bin/x86_64-prismos-gcc" ] || {
        echo "ports/bash: no toolchain in $PREFIX -- run \`make mlibc\` first" >&2
        exit 1
}
[ -f "$SYSROOT/usr/lib/libc.a" ] || {
        echo "ports/bash: no libc.a in the sysroot -- run \`make mlibc\` first" >&2
        exit 1
}

# ---- stage: fetch -------------------------------------------------------------
# The tarball, once, into the shared sources directory, then one
# idempotent graduation: bash's support/config.sub learns the prismos OS
# word, the way ports/toolchain taught binutils and gcc (the anchor is
# the serenity* entry every modern config.sub carries).  No source patch:
# bash 5.3's code builds against mlibc as-is -- the mlibc port grew the
# three sysdeps bash's start-up asked for instead (getresuid / getresgid,
# gethostname; see ports/mlibc).
do_fetch() {
        mkdir -p "$SRC"
        cd "$SRC"
        f=bash-$BASH_VER.tar.gz
        d=bash-$BASH_VER
        if [ ! -f "$f" ]; then
                say fetch "$f"
                fetch_tar "$f" "$GNU/bash/$f" "https://ftp.gnu.org/gnu/bash/$f"
        elif [ ! -d "$d" ] && ! tar tf "$f" >/dev/null 2>&1; then
                say fetch "$f: not a readable tarball (a failed download saved an error page), refetching"
                rm -f "$f"
                say fetch "$f"
                fetch_tar "$f" "$GNU/bash/$f" "https://ftp.gnu.org/gnu/bash/$f"
        fi
        if [ ! -d "$d" ]; then
                say fetch "extracting $f"
                tar xf "$f"
        fi
        sub=$d/support/config.sub
        if ! grep -q 'prismos\*' "$sub"; then
                sed -i 's/| serenity\* /| serenity* | prismos* /' "$sub"
        fi
        grep -q 'prismos\*' "$sub" \
                || { echo "ports/bash: $sub was not taught the prismos triplet" >&2; exit 1; }
        say fetch "sources ready (bash-$BASH_VER), config.sub taught x86_64-prismos"
}

# ---- stage: cc ----------------------------------------------------------------
# prism-cc, the driver configure and make will call "the compiler": the
# userland port's recipe (a compile is x86_64-prismos-gcc with the do_prog
# discipline, a link is the static-PIE sandwich the kernel's loader applies
# itself).  -l answers: -lm / -lc / -lpthread / -lrt / -ldl / -lutil /
# -lresolv / -lcrypt live inside mlibc's libc.a and resolve to nothing;
# bash's own -lbuiltins / -lreadline / -lglob / -lsh / -ltilde resolve
# against the -L directories the Makefile spells (its in-tree libs), and
# libtermcap is handed over as the explicit archive ./lib/termcap/
# libtermcap.a.
do_cc() {
        mkdir -p "$WORK"
        cat > "$WORK/prism-cc" <<'EOF'
#!/bin/sh
# prism-cc -- the compiler driver of the bash port (generated by
# ports/bash/build.sh): bash's configure and make talk to it as CC, and it
# answers with PrismOS objects and the static PIE the kernel's loader
# expects.  Same discipline as ports/userland's driver; bash adds nothing
# the driver does not already answer.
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
        out= objs= archives= libs= ldirs= srcs= tmpobjs=
        while [ $# -gt 0 ]; do
                case "$1" in
                -o)         out=$2; shift 2 ;;
                --version|-v|-V|-qversion|-dumpversion|-dumpmachine|-print-*)
                            exec "$CCRAW" "$@" ;;
                -I*|-D*|-U*|-g*|-O*|-f*|-W*|-m*|-pedantic*|-std*|-c|-pedantic)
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
                                -isystem "$SYSROOT/usr/include" -c "$f" -o "$o"; then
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
                m|c|pthread|rt|dl|util|resolv|crypt) continue ;;  # inside mlibc's libc.a
                esac
                found=
                for d in $ldirs; do
                        if [ -f "$d/lib$l.a" ]; then found="$d/lib$l.a"; break; fi
                done
                [ -n "$found" ] || { echo "prism-cc: cannot resolve -l$l" >&2; exit 1; }
                resolved="$resolved $found"
        done

        # -z muldefs: configure's probes and bash's own lib/sh carry small
        # replacements (getenv and friends) that libc.a's member may also
        # define; the first definition wins, the package's objects come
        # before libc.a, exactly the static-link rule the userland port set.
        "$LD" -m elf_x86_64 -pie --no-dynamic-linker -z separate-code \
                -z max-page-size=4096 -z noexecstack -z norelro -z muldefs -e _start \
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
        say cc "$WORK/prism-cc (compile: $PREFIX/bin/x86_64-prismos-gcc, link: the static-PIE sandwich)"
}

# On PrismOS itself (usr/ports/toolchain/native.sh) this is a native build:
# configure may run what it compiles.
build_triplet() { # config.guess
        case $(uname -s) in
        PrismOS) echo x86_64-prismos ;;
        *)       sh "$1" ;;
        esac
}

# ---- stage: build ---------------------------------------------------------------
# Out-of-tree configure + make, with the cross answers set in the
# environment (see the header).  CC_FOR_BUILD runs on the host: the
# table generators are ordinary host programs, and -std=gnu17 keeps
# bashansi.h's `typedef unsigned char bool` legal under GCC 16's C23
# default.  The build writes the shell to obj/bash.
do_build() {
        [ -d "$SRC/bash-$BASH_VER" ] || do_fetch
        [ -x "$WORK/prism-cc" ] || do_cc
        rm -rf "$WORK/obj"
        mkdir -p "$WORK/obj"
        cd "$WORK/obj"
        say build "configure --host=x86_64-prismos (readline + bundled termcap, no NLS)"
        bash_cv_wexitstatus_offset=8 \
        bash_cv_termcap_lib=gnutermcap \
        bash_cv_sys_named_pipes=missing \
        bash_cv_job_control_missing=present \
        CC="$WORK/prism-cc" \
        AR="$PREFIX/bin/x86_64-prismos-ar" \
        RANLIB="$PREFIX/bin/x86_64-prismos-ranlib" \
        CFLAGS="-O2" \
        "$SRC/bash-$BASH_VER/configure" \
                --build="$(build_triplet "$SRC/bash-$BASH_VER/support/config.guess")" \
                --host=x86_64-prismos \
                --prefix=/usr \
                --disable-nls \
                --without-bash-malloc \
                > "$WORK/configure.log" 2>&1 \
                || { tail -30 "$WORK/configure.log"; exit 1; }
        # The bundled termcap must be the one configure chose: no host
        # ncurses means no accidental dynamic dependency, and the static
        # archive is in the link line.
        grep -q '^TERMCAP_LIB = \./lib/termcap/libtermcap.a$' Makefile \
                || { echo "ports/bash: configure did not choose the bundled termcap" >&2; exit 1; }
        say build "make -j$JOBS (bash + readline + termcap, CC_FOR_BUILD = host cc -std=gnu17)"
        make -j"$JOBS" CC_FOR_BUILD="${CC_FOR_BUILD:-cc -std=gnu17}" \
                > "$WORK/build.log" 2>&1 \
                || { tail -40 "$WORK/build.log"; exit 1; }
        [ -f bash ] || { echo "ports/bash: obj/bash missing" >&2; exit 1; }
        say build "$WORK/obj/bash ($(du -h bash | cut -f1) unstripped)"
}

# ---- stage: stage ---------------------------------------------------------------
# The deliverable: build/bash-out/bash, stripped by the cross strip under
# the kernel's 4 MiB whole-file read, and the termcap database compiled
# from ports/nano/prism.src by the host tic's -C mode (its on-disk
# termcap format is stable; the target builds no progs).
do_stage() {
        [ -f "$WORK/obj/bash" ] || do_build
        mkdir -p "$OUT"
        say stage "stripping bash"
        $PREFIX/bin/x86_64-prismos-strip --strip-all -o "$OUT/bash" "$WORK/obj/bash"
        size=$(wc -c < "$OUT/bash")
        [ "$size" -le 4194304 ] \
                || { echo "ports/bash: $OUT/bash is $size bytes, over the kernel's 4 MiB read" >&2; exit 1; }
        say stage "$OUT/bash ($(du -h "$OUT/bash" | cut -f1))"
        # PrismOS has no tic yet: a termcap made on Linux serves there
        if [ "$(uname -s)" = PrismOS ] && ! command -v tic >/dev/null && [ -s "$OUT/termcap" ]; then
                say stage "no tic: keeping $OUT/termcap"
                return
        fi
        command -v tic >/dev/null || {
                echo "ports/bash: no host tic (the ncurses terminfo compiler) -- install ncurses-bin" >&2
                exit 1
        }
        say stage "the termcap (host tic -C <- ports/nano/prism.src)"
        tic -C "$REPO/usr/ports/nano/prism.src" > "$OUT/termcap" 2> "$WORK/tic.log" \
                || { cat "$WORK/tic.log"; exit 1; }
        grep -q '^prism|' "$OUT/termcap" \
                || { echo "ports/bash: the termcap has no prism entry" >&2; exit 1; }
        say stage "$OUT: $(ls "$OUT" | tr '\n' ' ')"
}

# ---- stage: verify --------------------------------------------------------------
# Three layers:
#   1. the loader's contract through verify.sh's custom mode, plus the
#      symbols that prove the three welded layers are really there:
#      readline (rl_initialize), the bundled termcap (tgetent), and the
#      mlibc sysdeps bash's start-up found missing (getresuid / getresgid,
#      gethostname).
#   2. the functional smoke under prism_emu, the repo's ptrace runner
#      (compiled from the repo root on the spot).  The runner has no fork:
#      the script rides builtins only (parameters, arithmetic, arrays,
#      [[ ]], functions, printf) and checks $? -- the cross answer
#      bash_cv_wexitstatus_offset=8 in action.
#   3. the static shape again at the deliverable: no DT_NEEDED, no
#      PT_INTERP, and the stripped file under 4 MiB.
do_verify() {
        [ -f "$OUT/bash" ] || do_stage
        say verify "the loader contract + symbols (verify.sh custom)"
        PRISM_VERIFY_SYMBOLS="rl_initialize tgetent getresuid getresgid gethostname" \
        sh "$REPO/usr/ports/toolchain/verify.sh" "$WORK/obj/bash" "$SYSROOT" custom
        say verify "smoke: bash --version under prism_emu"
        if [ "$(uname -s)" = PrismOS ]; then
                emu() { shift; "$@"; }  # its own programs run as they are
        else
                cc -O2 -w -o "$WORK/prism_emu" "$REPO/prism_emu.c" > /dev/null 2>&1
                emu() { "$WORK/prism_emu" "$@"; }
        fi
        version=$(emu "$OUT/bash" "$OUT/bash" --version 2>/dev/null | head -1)
        case "$version" in
        "GNU bash, version $BASH_VER"*)
                say verify "smoke: $version" ;;
        *)
                echo "ports/bash: prism_emu did not answer bash --version (got: $version)" >&2
                exit 1 ;;
        esac
        say verify "smoke: builtins, parameters, arrays, functions and \$? under prism_emu"
        # No subshell / external command: the runner's no-fork rule.  Every
        # line is a feature bash has and ash does not -- arithmetic for
        # loops, indexed arrays, [[ ]], local functions -- with the exit
        # status check that proves WEXITSTATUS_OFFSET=8 took.
        emu "$OUT/bash" "$OUT/bash" -c '
                false; echo st=$?
                true && echo ok
                [[ abc == a* ]] && echo glob
                arr=(one two three); echo ${arr[1]} ${#arr[@]}
                f() { echo fn:$1; }; f hi
                printf "%03d\n" 7
        ' > "$WORK/smoke.out" 2>/dev/null
        cat > "$WORK/smoke.want" <<'WANT'
st=1
ok
glob
two 3
fn:hi
007
WANT
        if ! diff -u "$WORK/smoke.want" "$WORK/smoke.out"; then
                echo "ports/bash: the prism_emu builtins smoke did not match" >&2
                exit 1
        fi
        say verify "smoke: six lines, text for text"
        RE=$PREFIX/bin/x86_64-prismos-readelf
        needed=$($RE -dW "$OUT/bash" | grep -c '(NEEDED)' || true)
        [ "$needed" = 0 ] || { echo "ports/bash: the stripped bash has DT_NEEDED entries" >&2; exit 1; }
        interp=$($RE -lW "$OUT/bash" | grep -c INTERP || true)
        [ "$interp" = 0 ] || { echo "ports/bash: the stripped bash has a PT_INTERP" >&2; exit 1; }
        size=$(wc -c < "$OUT/bash")
        [ "$size" -le 4194304 ] || { echo "ports/bash: the stripped bash is over 4 MiB" >&2; exit 1; }
        say verify "static PIE, no PT_INTERP / DT_NEEDED, $size bytes (under the 4 MiB read)"
}

case "$STAGE" in
        all)     do_fetch; do_cc; do_build; do_stage; do_verify ;;
        fetch)   do_fetch ;;
        cc)      do_cc ;;
        build)   do_build ;;
        stage)   do_stage ;;
        verify)  do_verify ;;
        *) echo "unknown stage: $STAGE (try: list)" >&2; exit 2 ;;
esac
