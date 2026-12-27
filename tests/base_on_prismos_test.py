#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
PrismOS builds its base system from source: the programs of usr/pkg, bash,
BusyBox, make, coreutils, diffutils, findutils and pkg-config.  PrismOS runs
programs on one processor, so four machines share the work, each with a disk
that brings the sources and takes the result.

    tests/base_on_prismos_test.py build/prismos-dev.img [qemu]
    OVERLAY=build/selfbase/overlay tests/dev_test.py build/prismos-dev.img

build/selfbase keeps a log and the result of each part; overlay/ has the
programs where the image has them, for the other tests of the dev image.
PARTS="pkgs busybox" builds only those; JOBS is the number of machines at a
time (4), TEST_MEM the memory of each (640M).  COMPARE=1 only compares the last
result again.
"""
import os
import re
import shutil
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from rustc_test import boot, prepare                 # noqa: E402

REPO = os.path.dirname(HERE)
USERLAND = "sh usr/ports/userland/build.sh --jobs 1 --only '%s'"
# name: (commands, source archives)
PARTS = {
    "pkgs": (["python3 tools/prism.py build", "python3 tools/prism.py install --dest /mnt/PrismOS/build/pkg-root"], []),
    "shell": (["sh usr/ports/bash/build.sh --jobs 1", USERLAND % "make pkg-config"],
              ["bash-5.3.tar.gz", "make-4.4.1.tar.gz", "pkg-config-0.29.2.tar.gz"]),
    "coreutils": ([USERLAND % "coreutils"], ["coreutils-9.5.tar.xz"]),
    "busybox": (["sh usr/ports/busybox/build.sh --jobs 1", USERLAND % "diffutils findutils"],
                ["busybox-1.37.0.tar.bz2", "diffutils-3.10.tar.xz", "findutils-4.10.0.tar.xz"]),
}
OUTS = ("pkg-out", "pkg-root", "bash-out", "busybox-out", "userland-out")
SCRIPT = """#!/bin/sh
export HOME=/root
mkdir -p /mnt; mount -t ext4 disk1 /mnt && cd /mnt/PrismOS || { echo "base: the end"; exit 1; }
(while sleep 60; do tail -n 1 /mnt/log | cut -c1-90; done) & p=$!
time sh /mnt/build.sh > /mnt/log 2>&1
r=$?
kill $p
[ $r = 0 ] && echo "build: ok" || tail -n 40 /mnt/log
grep -E 'MemFree|OomKills' /proc/meminfo
cd /; umount /mnt; sync
echo "base: the end"
"""


def sh(*argv, **kw):
    return subprocess.run(argv, check=True, **kw)


def make_disk(build, part, tmp):
    commands, archives = PARTS[part]
    tree = os.path.join(tmp, "tree")
    repo = os.path.join(tree, "PrismOS")
    shutil.copytree(os.path.join(REPO, "usr", "pkg"), os.path.join(repo, "usr", "pkg"), symlinks=True,
                    ignore=lambda d, names: ["build"] if os.path.exists(os.path.join(d, "prism.toml")) else [])
    for d in ("bash", "busybox", "userland", "toolchain", "mlibc/linux-headers"):
        shutil.copytree(os.path.join(REPO, "usr", "ports", d), os.path.join(repo, "usr", "ports", d))
    os.makedirs(os.path.join(repo, "tools"))
    shutil.copy2(os.path.join(REPO, "tools", "prism.py"), os.path.join(repo, "tools"))
    src = os.path.join(repo, "build", "toolchain-src")
    os.makedirs(src)
    for a in archives:
        shutil.copy2(os.path.join(build, "toolchain-src", a), src)
    if part == "shell":  # bash's termcap: PrismOS has no tic yet
        os.makedirs(os.path.join(repo, "build", "bash-out"))
        shutil.copy2(os.path.join(build, "bash-out", "termcap"), os.path.join(repo, "build", "bash-out"))
    with open(os.path.join(tree, "build.sh"), "w") as f:
        f.write("set -ex\nsh usr/ports/toolchain/native.sh\n" + "".join("time %s\n" % c for c in commands))
    disk = os.path.join(tmp, "disk.img")
    sh("mke2fs", "-q", "-t", "ext4", "-E", "root_owner=0:0", "-d", tree, disk, "1024M")
    shutil.rmtree(tree)
    return disk


def build_part(argv, part, image):
    """One machine, its console on stdout."""
    build = os.path.dirname(os.path.abspath(argv[1]))
    out = os.path.join(build, "selfbase", part)
    shutil.rmtree(out, ignore_errors=True)
    os.makedirs(out)
    disk = make_disk(build, part, out)
    text, missing = boot(argv, image, "base: the end", more=[
        "-drive", "id=out,file=%s,format=raw,if=none,snapshot=off" % disk,
        "-device", "ide-hd,drive=out,bus=ahci0.1",
        # to look into a machine that hangs: `gdbserver unix:PATH` there
        "-monitor", "unix:%s,server=on,wait=off" % os.path.relpath(os.path.join(out, "monitor"))])
    subprocess.run(["e2fsck", "-fn", disk], check=not missing)
    sh("debugfs", "-R", "dump /log %s" % os.path.join(out, "log"), disk, stderr=subprocess.DEVNULL)
    if missing or "build: ok" not in text:
        sys.exit("\nFAIL: %s (the disk is left in %s)" % (part, out))
    for d in OUTS:
        sh("debugfs", "-R", "rdump /PrismOS/build/%s %s" % (d, out), disk, stderr=subprocess.DEVNULL)
    os.remove(disk)


def text_size(tools, path):
    out = subprocess.run([tools + "readelf", "-SW", path], capture_output=True, text=True).stdout
    found = re.search(r" \.text +PROGBITS +\w+ +\w+ +(\w+)", out)
    return int(found[1], 16) if found else None


def compare(build, parts):
    """The same files as Linux makes, and overlay/."""
    base = os.path.join(build, "selfbase")
    tools = os.path.join(build, "toolchain", "usr", "bin", "x86_64-prismos-")
    over = os.path.join(base, "overlay")
    shutil.rmtree(over, ignore_errors=True)
    bin_ = os.path.join(over, "usr", "bin")
    os.makedirs(bin_)
    bad = n = same = 0
    for part in parts:
        top = os.path.join(base, part)
        for d in OUTS:
            for path, _, files in os.walk(os.path.join(top, d)):
                for f in files:
                    here = os.path.join(path, f)
                    if d == "pkg-root":
                        there = os.path.join(over, os.path.relpath(here, os.path.join(top, d)))
                        os.makedirs(os.path.dirname(there), exist_ok=True)
                        shutil.copy2(here, there)
                        continue
                    linux = os.path.join(build, os.path.relpath(here, top))
                    a, b = text_size(tools, linux), text_size(tools, here)
                    if b is None:  # a list, a script: the same text
                        with open(linux, "rb") as x, open(here, "rb") as y:
                            ok = x.read() == y.read()
                    else:
                        ok = a is not None and abs(a - b) <= a // 50
                        n += 1
                        same += a == b
                        if d != "pkg-out":
                            shutil.copy2(here, os.path.join(bin_, f))
                    if a != b or not ok:
                        print("%-24s text %s bytes on Linux, %s on PrismOS%s" % (f, a, b, "" if ok else "  BAD"))
                    bad += not ok
        # and every file Linux makes
        for d in ("pkg-out",) if part == "pkgs" else ():
            for f in set(os.listdir(os.path.join(build, d))) - set(os.listdir(os.path.join(top, d))):
                print("%-24s missing on PrismOS" % f)
                bad += 1
    print("%d programs, %d with exactly Linux's code size, %d problems" % (n, same, bad))
    return bad


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    os.environ.setdefault("TEST_TIMEOUT", "5400")
    os.environ.setdefault("TEST_MEM", "640M")
    if os.environ.get("PART"):
        return build_part(sys.argv, os.environ["PART"], os.environ["IMAGE"])
    build = os.path.dirname(os.path.abspath(sys.argv[1]))
    base = os.path.join(build, "selfbase")
    os.makedirs(base, exist_ok=True)
    parts = os.environ.get("PARTS", "").split() or list(PARTS)
    failed = []
    if not os.environ.get("COMPARE"):
        image = prepare(sys.argv, "ninja", SCRIPT, {})
        waiting, running = list(parts), {}
        while waiting or running:
            while waiting and len(running) < int(os.environ.get("JOBS", "4")):
                part = waiting.pop(0)
                with open(os.path.join(base, part + ".log"), "w") as log:
                    running[part] = (time.time(), subprocess.Popen(
                        [sys.executable, "-u", os.path.abspath(__file__), *sys.argv[1:]],
                        env={**os.environ, "PART": part, "IMAGE": image},
                        stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT))
                print("%-10s started" % part, flush=True)
            for part, (start, p) in list(running.items()):
                if p.poll() is not None:
                    del running[part]
                    failed += [part] * bool(p.returncode)
                    print("%-10s %s after %d s" % (part, "FAILED" if p.returncode else "ok",
                                                   time.time() - start), flush=True)
            time.sleep(1)
    bad = compare(build, [p for p in parts if p not in failed])
    if failed or bad:
        sys.exit("\nFAIL: the base system on PrismOS (%s; logs in %s)" % (" ".join(failed) or "differences", base))
    print("\nthe base system is built on PrismOS")


if __name__ == "__main__":
    main()
