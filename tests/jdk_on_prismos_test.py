#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
PrismOS builds OpenJDK 17: first autoconf, zip and file, then the whole JDK,
with the JDK of build/openjdk/out (usr/ports/openjdk/build.sh on Linux) to run
javac.  The results take their place in build/selfbase/openjdk:

    openjdk-out  jdktools-out  log

Hours: PrismOS runs programs on one processor.  The disk of the build is kept
in build/selfbase/openjdk/disk.img until it is done; RESUME=1 goes on with it.
TEST_MEM is the memory of the machine (4096M).

    tests/jdk_on_prismos_test.py [qemu]
"""
import os
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from packaged import BUILD, REPO, run                # noqa: E402

ARCHIVES = ("OpenJDK17U-jdk-sources_17.0.21.1_2.tar.gz", "cups-2.4.11-source.tar.gz",
            "autoconf-2.72.tar.xz", "file-5.46.tar.gz", "zip30.tar.gz")
SCRIPT = """#!/bin/sh
export HOME=/root
mkdir -p /mnt; mount -t ext4 disk1 /mnt && cd /mnt/PrismOS || { echo "jdk: the end"; exit 1; }
(cd /; while sleep 60; do tail -n 1 /mnt/log /mnt/PrismOS/build/openjdk/compile.log 2>/dev/null | grep . | tail -n 1 | cut -c1-90; done) & p=$!
time bash /mnt/build.sh >> /mnt/log 2>&1
r=$?
kill $p
[ $r = 0 ] && echo "build: ok" || tail -n 40 /mnt/log
grep -E 'MemFree|OomKills' /proc/meminfo
cd /; umount /mnt; sync
echo "jdk: the end"
"""
BUILD_SH = """set -ex
export TMPDIR=/mnt/tmp
mkdir -p $TMPDIR
[ -f tools.done ] || { sh usr/ports/openjdk/tools.sh; touch tools.done; }
cp -a build/jdktools-out/. /
for s in fetch patch configure; do
    [ -f $s.done ] || { sh usr/ports/openjdk/build.sh --jobs 1 stage $s; touch $s.done; }
done
sh usr/ports/openjdk/build.sh --jobs 1 stage compile
sh usr/ports/openjdk/build.sh stage install
"""


def main():
    out = os.path.join(BUILD, "selfbase", "openjdk")
    disk = os.path.join(out, "disk.img")
    if os.environ.get("RESUME") != "1":
        shutil.rmtree(out, ignore_errors=True)
        tree = os.path.join(out, "tree")
        repo = os.path.join(tree, "PrismOS")
        os.makedirs(os.path.join(repo, "build", "toolchain-src"))
        shutil.copytree(os.path.join(REPO, "usr/ports/openjdk"), os.path.join(repo, "usr/ports/openjdk"), symlinks=True)
        shutil.copytree(os.path.join(REPO, "usr/ports/glib/compat"), os.path.join(repo, "usr/ports/glib/compat"))
        for a in ARCHIVES:
            shutil.copy2(os.path.join(BUILD, "toolchain-src", a), os.path.join(repo, "build", "toolchain-src"))
        with open(os.path.join(tree, "build.sh"), "w") as f:
            f.write(BUILD_SH)
        subprocess.run(["mke2fs", "-q", "-t", "ext4", "-E", "root_owner=0:0", "-d", tree, disk, "8192M"], check=True)
        shutil.rmtree(tree)
    else:                       # with the recipe as it is now
        port = os.path.join(REPO, "usr/ports/openjdk")
        orders = "".join("rm %s/%s\nwrite %s/%s %s/%s\nsif %s/%s mode 0100755\n" % (("/PrismOS/usr/ports/openjdk", f, port, f) + 2 * ("/PrismOS/usr/ports/openjdk", f))
                         for f in ("build.sh", "tools.sh", "prism-c++", "prismos.patch"))
        subprocess.run(["debugfs", "-w", "-f", "-", disk], input=orders, text=True, check=True, stdout=subprocess.DEVNULL)
    with tempfile.TemporaryDirectory(dir=BUILD, prefix="jdk-test.") as tmp:
        text, missing = run(tmp, [os.path.join(BUILD, "openjdk", "out")], SCRIPT, {}, "jdk: the end", *sys.argv[1:2],
                            memory=os.environ.get("TEST_MEM", "4096M"), timeout=int(os.environ.get("TEST_TIMEOUT", "21600")),
                            more=["-drive", "id=out,file=%s,format=raw,if=none,snapshot=off,cache=unsafe" % disk,
                                  "-device", "ide-hd,drive=out,bus=ahci0.1"])
    subprocess.run(["e2fsck", "-fp" if missing else "-fn", disk], check=not missing)
    for f in "log", "PrismOS/build/openjdk/compile.log", "PrismOS/build/openjdk/configure.log":
        subprocess.run(["debugfs", "-R", "dump /%s %s" % (f, os.path.join(out, os.path.basename(f))), disk],
                       stderr=subprocess.DEVNULL)
    if missing or "build: ok" not in text:
        sys.exit("\nFAIL: OpenJDK on PrismOS (the disk is left in %s)" % out)
    for d in "jdktools-out", "openjdk/out":
        to = os.path.join(out, d.replace("/", "-"))
        os.mkdir(to)
        subprocess.run(["debugfs", "-R", "rdump /PrismOS/build/%s/usr %s" % (d, to), disk],
                       check=True, stderr=subprocess.DEVNULL)
    os.remove(disk)
    print("\nPrismOS built OpenJDK 17: " + out)


if __name__ == "__main__":
    main()
