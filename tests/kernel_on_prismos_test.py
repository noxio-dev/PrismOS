#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
PrismOS builds its own kernel: the working tree goes into the dev image, `make
kernel` runs there under QEMU, the machine reboots on the result, and the new
kernel must be the one that answers.  Takes minutes.  With PART=loader, the
boot loader instead: built there, brought back on a second disk, and
tests/loader_test.py boots it here, BIOS and UEFI; it stays in build/selfbuild.
(sh usr/ports/rustc/build.sh stages rustc and cargo, make dev.)

    tests/kernel_on_prismos_test.py build/prismos-dev.img [qemu [ovmf_code ovmf_vars]]
"""
import os
import re
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from dev_test import SHELL_PROMPT                    # noqa: E402
from rustc_test import run                           # noqa: E402

REPO = os.path.dirname(HERE)
SCRIPT = """#!/bin/sh
export HOME=/root CARGO_TERM_COLOR=never
echo "before: $(uname -v)"
cd /root/PrismOS
make kernel 2>/tmp/err
r=$?
[ $r = 0 ] || tail -40 /tmp/err
grep Finished /tmp/err
grep -E 'MemFree|SwapFree|OomKills' /proc/meminfo
[ $r = 0 ] || { echo "make: FAIL"; echo "kernel: the end"; exit 1; }
echo "make: ok"
ls -l build/kernel
cp build/kernel /boot/kernel/kernel && sync && reboot
sleep 60
"""


LOADER = ("boot0.bin", "boot1.bin", "boot0vbr.bin", "loader.bin", "loader.efi")
LOADER_SCRIPT = """#!/bin/sh
export HOME=/root
cd /root/PrismOS
uname -a
time make %s >/tmp/out 2>&1
r=$?
[ $r = 0 ] || tail -40 /tmp/out
grep -c gcc /tmp/out
mkdir -p /mnt; mount -t ext4 disk1 /mnt
(cd build && ls -l %s && cp %s /mnt) || r=1
umount /mnt; sync
[ $r = 0 ] && echo "make: ok"
echo "loader: the end"
""" % (" ".join("build/" + f for f in LOADER), " ".join(LOADER), " ".join(LOADER))


def sources():
    """The working tree, as files of the image: /root/PrismOS."""
    names = subprocess.run(["git", "ls-files", "-co", "--exclude-standard", "-z"], cwd=REPO,
                           check=True, capture_output=True, text=True).stdout.split("\0")
    files = {}
    for n in filter(None, names):
        path = os.path.join(REPO, n)
        if os.path.isfile(path) and not os.path.islink(path):
            with open(path, "rb") as f:
                files["root/PrismOS/" + n] = f.read()
    return files


def loader(files):
    with tempfile.TemporaryDirectory(prefix="loader-out.") as tmp:
        disk = os.path.join(tmp, "out.img")
        subprocess.run(["mke2fs", "-q", "-t", "ext4", "-E", "root_owner=0:0", disk, "32M"],
                       check=True)
        text, missing = run(sys.argv, "gcc", LOADER_SCRIPT, files, "loader: the end", more=[
            "-drive", "id=out,file=%s,format=raw,if=none,snapshot=off" % disk,
            "-device", "ide-hd,drive=out,bus=ahci0.1"])
        if missing or "make: ok" not in text:
            sys.exit("\nFAIL: loader built on PrismOS")
        out = os.path.join(tmp, "out")
        os.mkdir(out)
        for f in LOADER:
            subprocess.run(["debugfs", "-R", "dump /%s %s" % (f, os.path.join(out, f)), disk],
                           check=True, stderr=subprocess.DEVNULL)
        print("\nloader built on PrismOS, booting it", flush=True)
        qemu = sys.argv[2] if len(sys.argv) > 2 else "qemu-system-x86_64"
        r = subprocess.run([sys.executable, os.path.join(HERE, "loader_test.py"), out,
                            os.path.join(REPO, "build", "kernel"), qemu, *sys.argv[3:5]]).returncode
        if r == 0:                              # for its package (tools/mkprkgs.py)
            keep = os.path.join(REPO, "build", "selfbuild")
            os.makedirs(keep, exist_ok=True)
            for f in LOADER:
                shutil.copy(os.path.join(out, f), keep)
        sys.exit(r)


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    files = sources()
    if os.environ.get("PART") == "loader":
        loader(files)
    # typed after the reboot; the words it prints are not in it
    again = 'echo "after: $(uname -v)"; cargo --version; echo "kernel: the" end\r'
    os.environ.setdefault("TEST_TIMEOUT", "900")
    text, missing = run(sys.argv, "cargo", SCRIPT, files, "kernel: the end",
                        steps=[(SHELL_PROMPT, again, 1, 2)])
    old = re.search(r"before: (#\d+ [^\r\n]*)", text)
    new = re.search(r"after: (#\d+ [^\r\n]*)", text)
    if missing or not old or not new or old[1] == new[1] or "make: ok" not in text:
        print("\nFAIL: kernel built on PrismOS: %s -> %s" % (old and old[1], new and new[1]))
        sys.exit(1)
    print("\nkernel built on PrismOS and booted: %s -> %s" % (old[1], new[1]))


if __name__ == "__main__":
    main()
