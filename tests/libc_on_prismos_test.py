#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
PrismOS builds its C library: a second disk brings mlibc's sources with the
port applied, Meson, Ninja and the native g++ make libc.a, libc.so and ld.so,
and what comes back is compared with the one made on Linux.  It takes about
15 minutes.  build/selflibc keeps the result; its overlay/ has the libraries,
the loader and the start files as an image has them, for the other tests:

    tests/libc_on_prismos_test.py build/prismos-dev.img [qemu]
    OVERLAY=build/selflibc/overlay tests/dev_test.py build/prismos-dev.img

COMPARE=1 only compares the last result again.
"""
import os
import re
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from rustc_test import run                           # noqa: E402

REPO = os.path.dirname(HERE)
LIBS = ("libc.so", "ld.so", "libc.a", "crt1.o", "Scrt1.o", "crti.o", "crtn.o")
SCRIPT = """#!/bin/sh
export HOME=/root
mkdir -p /mnt; mount -t ext4 disk1 /mnt && cd /mnt/PrismOS || { echo "libc: the end"; exit 1; }
(while sleep 60; do tail -n 1 /mnt/log | cut -c1-90; done) & p=$!
time sh usr/ports/toolchain/build.sh --prefix /usr --sysroot /mnt/out --jobs 1 stage dynlib > /mnt/log 2>&1 &&
    gcc -c -o /mnt/out/usr/lib/rcrt1.o tools/rcrt1.S >> /mnt/log 2>&1
r=$?
kill $p
[ $r = 0 ] && echo "build: ok" || tail -n 30 /mnt/log
ls -l /mnt/out/usr/lib
grep -E 'MemFree|SwapFree|OomKills' /proc/meminfo
cd /; umount /mnt; sync
echo "libc: the end"
"""


def sh(*argv, **kw):
    return subprocess.run(argv, check=True, **kw)


def output(*argv):
    return subprocess.run(argv, check=True, capture_output=True, text=True).stdout


def exports(tools, path):
    return {tuple(l.split()[-2:]) for l in output(tools + "nm", "-D", "--defined-only", path).splitlines()}


def compare(tools, sysroot, out):
    lib = os.path.join(out, "out", "usr", "lib")
    bad = [f for f in LIBS if not os.path.exists(os.path.join(lib, f))]
    print("\nmissing files: %s" % (", ".join(bad) or "none"))
    over = os.path.join(out, "overlay", "usr", "lib")
    shutil.rmtree(os.path.join(out, "overlay"), ignore_errors=True)
    os.makedirs(over)
    for f in "libc.so", "ld.so":
        here, there = os.path.join(sysroot, f), os.path.join(lib, f)
        diff = exports(tools, here) ^ exports(tools, there)
        size = [int(re.search(r" \.text +PROGBITS +\w+ +\w+ +(\w+)", output(tools + "readelf", "-SW", p))[1], 16)
                for p in (here, there)]
        print("%-8s text %s bytes on Linux, %s on PrismOS; exports: %s" % (
            f, *size, "the same" if not diff else "%d differ: %s" % (len(diff), sorted(diff)[:8])))
        bad += [f] * bool(diff)
        sh(tools + "strip", "--strip-all", "-o", os.path.join(over, f), there)
        os.chmod(os.path.join(over, f), 0o755)
    # what programs link with, as tools/gcc-specs.sh and devroot.sh have it
    for f in os.listdir(lib):
        path = os.path.join(over, f)
        if os.path.isfile(os.path.join(lib, f)) and not os.path.exists(path) and f.endswith((".o", ".a", ".so")) \
                and "ssp" not in f:
            shutil.copy2(os.path.join(lib, f), path)
            if f.endswith((".a", ".so")):
                sh(tools + "strip", "--strip-debug", path)
    sys.exit(bool(bad))


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    build = os.path.dirname(os.path.abspath(sys.argv[1]))
    tools = os.path.join(build, "toolchain", "usr", "bin", "x86_64-prismos-")
    sysroot = os.path.join(build, "toolchain", "usr", "x86_64-prismos", "usr", "lib")
    out = os.path.join(build, "selflibc")
    if os.environ.get("COMPARE"):  # the last result again
        compare(tools, sysroot, out)
    with tempfile.TemporaryDirectory(dir=build, prefix="libc-test.") as tmp:
        tree, disk = os.path.join(tmp, "tree"), os.path.join(tmp, "disk.img")
        for d in "mlibc", "toolchain":
            shutil.copytree(os.path.join(REPO, "usr", "ports", d),
                            os.path.join(tree, "PrismOS", "usr", "ports", d))
        shutil.copytree(os.path.join(build, "mlibc"), os.path.join(tree, "PrismOS", "build", "mlibc"),
                        symlinks=True, ignore=shutil.ignore_patterns(".git", "tests", "benchmarks"))
        os.mkdir(os.path.join(tree, "PrismOS", "tools"))
        shutil.copy2(os.path.join(REPO, "tools", "rcrt1.S"), os.path.join(tree, "PrismOS", "tools"))
        sh("mke2fs", "-q", "-t", "ext4", "-E", "root_owner=0:0", "-d", tree, disk, "1536M")
        os.environ.setdefault("TEST_TIMEOUT", "4500")
        text, missing = run(sys.argv, "ninja", SCRIPT, {}, "libc: the end", more=[
            "-drive", "id=out,file=%s,format=raw,if=none,snapshot=off" % disk,
            "-device", "ide-hd,drive=out,bus=ahci0.1"])
        subprocess.run(["e2fsck", "-fn", disk], check=not missing)
        shutil.rmtree(out, ignore_errors=True)
        os.mkdir(out)
        for what in "out", "log":
            sh("debugfs", "-R", "%s /%s %s" % ("rdump" if what == "out" else "dump", what,
                                               out if what == "out" else os.path.join(out, "log")),
               disk, stderr=subprocess.DEVNULL)
    if missing or "build: ok" not in text:
        sys.exit("\nFAIL: mlibc on PrismOS (%s)" % os.path.join(out, "log"))
    compare(tools, sysroot, out)


if __name__ == "__main__":
    main()
