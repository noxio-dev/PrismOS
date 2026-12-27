#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
PrismOS makes a PrismOS disk image: a second disk brings the root tree and the
loaders, tools/mkimage.py runs in the guest with PrismOS's mke2fs, debugfs,
mkfs.fat and mtools, and the image that comes back is checked and booted here,
BIOS and UEFI.  Without the Alpine tree (/usr/linux) unless FULL=1.

    tests/image_on_prismos_test.py build/prismos-dev.img [qemu [ovmf_code ovmf_vars]]
"""
import os
import re
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from boot_test import run_vm                         # noqa: E402
from dev_test import SHELL_PROMPT                    # noqa: E402
from qemu_common import kvm_flags                    # noqa: E402
from rustc_test import run                           # noqa: E402

REPO = os.path.dirname(HERE)
FULL = os.environ.get("FULL") == "1"
ROOT_MIB = 1536 if FULL else 768
SCRIPT = """#!/bin/sh
mkdir -p /mnt; mount -t ext4 disk1 /mnt && cd /mnt || { echo "image: the end"; exit 1; }
mkdir tmp; export TMPDIR=/mnt/tmp
time python3 tools/mkimage.py --inc prism.inc --boot0 boot0.bin --boot1 boot1.bin \\
    --loader loader.bin --esp-dir esp --root-dir root --root-size %d --swap-size 0 -o new.img
[ $? = 0 ] && echo "mkimage: ok"
grep -E 'MemFree|OomKills' /proc/meminfo
cd /; umount /mnt; sync
echo "image: the end"
""" % ROOT_MIB


def sh(*argv, **kw):
    return subprocess.run(argv, check=True, **kw)


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    build = os.path.dirname(os.path.abspath(sys.argv[1]))
    qemu = sys.argv[2] if len(sys.argv) > 2 else "qemu-system-x86_64"
    with tempfile.TemporaryDirectory(dir=build, prefix="image-test.") as tmp:  # GiBs: not /tmp
        tree, disk = os.path.join(tmp, "tree"), os.path.join(tmp, "disk.img")
        os.mkdir(tree)
        shutil.copytree(os.path.join(build, "root"), os.path.join(tree, "root"), symlinks=True,
                        ignore=lambda d, _: [] if FULL or d != os.path.join(build, "root", "usr")
                        else ["linux"])
        with open(os.path.join(tree, "root", "boot", "loader.conf"), "a") as f:
            f.write('\nkernel_options="-v"\n')
        ks = os.path.join(tree, "root", "etc", "keyboard-setup")
        with open(ks, "w") as f:
            f.write("#!/bin/sh\nexit 0\n")
        os.chmod(ks, 0o755)
        shutil.copytree(os.path.join(build, "esp"), os.path.join(tree, "esp"))
        os.mkdir(os.path.join(tree, "tools"))
        shutil.copy(os.path.join(REPO, "tools", "mkimage.py"), os.path.join(tree, "tools"))
        shutil.copy(os.path.join(REPO, "sys", "include", "prism.inc"), tree)
        for f in "boot0.bin", "boot1.bin", "loader.bin":
            shutil.copy(os.path.join(build, f), tree)
        sh("mke2fs", "-q", "-t", "ext4", "-E", "root_owner=0:0", "-d", tree, disk,
           "%dM" % (5120 if FULL else 3072))
        shutil.rmtree(tree)

        os.environ.setdefault("TEST_TIMEOUT", "400")
        text, missing = run(sys.argv, "mke2fs", SCRIPT, {}, "image: the end", more=[
            "-drive", "id=out,file=%s,format=raw,if=none,snapshot=off" % disk,
            "-device", "ide-hd,drive=out,bus=ahci0.1"])
        if missing or "mkimage: ok" not in text:
            sys.exit("\nFAIL: mkimage.py on PrismOS")
        subprocess.run(["e2fsck", "-fn", disk], check=True)
        image = os.path.join(tmp, "new.img")
        sh("debugfs", "-R", "dump /new.img " + image, disk, stderr=subprocess.DEVNULL)
        os.remove(disk)
        lba = int(re.search(r"root @ LBA (\d+)", text[text.rindex("ESP @ LBA"):])[1])
        sh("e2fsck", "-fn", "%s?offset=%d" % (image, lba * 512))
        esp = os.path.join(tmp, "esp.img")
        with open(image, "rb") as f, open(esp, "wb") as out:
            f.seek(2048 * 512)
            out.write(f.read((lba - 4096 - 2048) * 512))
        sh("fsck.fat", "-n", esp)

        base = [qemu] + kvm_flags() + [
            "-snapshot", "-m", "1024M", "-smp", "2", "-display", "none", "-no-reboot",
            "-chardev", "stdio,id=ser,signal=off", "-serial", "chardev:ser",
            "-device", "ahci,id=ahci0", "-drive", "id=boot,file=%s,format=raw,if=none" % image,
            "-device", "ide-hd,drive=boot,bus=ahci0.0"]
        kinds = {"bios": base}
        if len(sys.argv) > 4 and all(map(os.path.exists, sys.argv[3:5])):
            nvram = os.path.join(tmp, "vars.fd")
            shutil.copy(sys.argv[4], nvram)
            kinds["uefi"] = base + [
                "-drive", "if=pflash,format=raw,readonly=on,file=" + sys.argv[3],
                "-drive", "if=pflash,format=raw,file=" + nvram]
        bad = 0
        for kind, cmd in kinds.items():
            _, missing = run_vm(cmd, [(SHELL_PROMPT, 'echo "up as $(id -u)"; ls -ld /etc\r', 1)],
                                ["PrismOS loader (%s)" % kind, "up as 0", "root root"],
                                120, autologin=True)
            print("\nimage made on PrismOS, %s: %s" % (kind, "FAIL, no " + ", ".join(missing)
                                                       if missing else "boots, logs in"))
            bad += bool(missing)
        sys.exit(bool(bad))


if __name__ == "__main__":
    main()
