#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
PrismOS mounts the volume it was booted from and leaves the others alone.

    tests/root_test.py build/prismos-dev.img [qemu [OVMF_CODE OVMF_VARS]]

Every machine also holds the disk of another Linux (an ext4 volume with an
/sbin/init and a dirty journal flag): not one byte of it may change.  With
OVMF the UEFI loader is tested too.
"""
import concurrent.futures
import contextlib
import hashlib
import io
import os
import re
import shutil
import subprocess
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from boot_test import run_vm                         # noqa: E402
from dev_test import SHELL_PROMPT, verbose_variant   # noqa: E402
from qemu_common import kept_awake, kvm_flags                    # noqa: E402

DEVICES = {
    "SATA": ["-device", "ahci,id=ahci0", "-device", "ide-hd,bus=ahci0.0,drive=%s"],
    "NVMe": ["-device", "nvme,serial=n0,drive=%s"],
    "USB": ["-device", "qemu-xhci", "-device", "usb-storage,drive=%s"],
    # the firmware reads it, the kernel has no driver (like a disk behind Intel VMD)
    "unseen": ["-device", "virtio-blk-pci,drive=%s"],
}


def foreign_linux(path, tmp):
    tree = os.path.join(tmp, "linux")
    os.makedirs(os.path.join(tree, "sbin"))
    os.makedirs(os.path.join(tree, "dev"))
    with open(os.path.join(tree, "sbin", "init"), "w") as f:
        f.write("not PrismOS\n")
    subprocess.run(["mke2fs", "-q", "-F", "-t", "ext4", "-d", tree, path, "64M"], check=True)
    # as after a power cut: a read-write mount would replay the journal
    subprocess.run(["debugfs", "-w", "-R", "feature needs_recovery", path],
                   check=True, stderr=subprocess.DEVNULL)


def digest(path):
    with open(path, "rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    installed = os.path.abspath(sys.argv[1])        # quiet: silent on the serial line
    build = os.path.dirname(installed)
    image = verbose_variant(build, int(os.environ.get("DEV_ROOT_SIZE", "2048")))
    qemu = sys.argv[2] if len(sys.argv) > 2 else "qemu-system-x86_64"
    ovmf = sys.argv[3:5] if len(sys.argv) > 4 and all(sys.argv[3:5]) else None
    tmp = tempfile.mkdtemp()

    def machine(name, uefi, boot, others, mounts=True):
        """others: [(bus, "linux" | "installed")], placed before the boot disk"""
        linux = os.path.join(tmp, name + ".linux")
        shutil.copyfile(os.path.join(tmp, "linux.img"), linux)
        cmd = [qemu] + kvm_flags() + ["-m", "768M", "-display", "none", "-no-reboot", "-net", "none",
                                      "-chardev", "stdio,id=ser,signal=off", "-serial", "chardev:ser"]
        if uefi:
            varstore = os.path.join(tmp, name + ".vars")
            shutil.copyfile(ovmf[1], varstore)
            cmd += ["-machine", "q35",
                    "-drive", "if=pflash,format=raw,readonly=on,file=" + ovmf[0],
                    "-drive", "if=pflash,format=raw,file=" + varstore]
        for i, (bus, what) in enumerate(others + [(boot, "boot")]):
            path = {"linux": linux, "installed": installed, "boot": image}[what]
            cmd += ["-drive", "id=d%d,file=%s,format=raw,if=none,snapshot=%s"
                    % (i, path, "off" if what == "linux" else "on")]
            cmd += [a % ("d%d" % i) if "%s" in a else a for a in DEVICES[bus]]
            if what == "boot":
                cmd[-1] += ",bootindex=0"
        before = digest(linux)
        if mounts:
            steps = [(SHELL_PROMPT, "touch /written; sync; echo ROOT-$((40 + 2))\r", 1)]
            expect = ["ROOT-42"]
        else:
            steps, expect = [], ["is on no disk the kernel can see; nothing mounted"]
        with kept_awake(cmd, os.path.join(tmp, name + ".mon")):
            text, missing = run_vm(cmd, steps, expect, 90, autologin=True)
        bad = ["missing: %s" % m for m in missing]
        disks = dict(re.findall(r"disk +(\d+): (\S+) \d+ MiB", text))
        root = re.search(r"Mounting /: disk (\d+)", text)
        if mounts and (not root or disks.get(root.group(1)) != boot.lower()):
            bad.append("root is %s of %s, not the %s disk" % (root and root.group(0), disks, boot))
        swap = re.search(r"swap +: enabled disk(\d+)", text)
        if root and swap and swap.group(1) != root.group(1):
            bad.append("swaps on another system's disk")
        if not mounts and root:
            bad.append("mounted " + root.group(0))
        if digest(linux) != before:
            bad.append("the other Linux was written to")
        return name, bad, text

    try:
        foreign_linux(os.path.join(tmp, "linux.img"), tmp)
        jobs = [("bios-usb", False, "USB", [("SATA", "linux")]),
                ("bios-nvme", False, "NVMe", [("SATA", "linux")]),
                ("bios-unseen", False, "unseen", [("SATA", "linux")], False)]
        if ovmf:
            jobs += [("uefi-usb", True, "USB", [("NVMe", "linux")]),
                     ("uefi-usb-installed", True, "USB", [("NVMe", "installed")]),
                     ("uefi-unseen", True, "unseen", [("NVMe", "linux")], False)]
        failed = 0
        with contextlib.redirect_stdout(io.StringIO()):
            with concurrent.futures.ThreadPoolExecutor(3) as pool:
                results = list(pool.map(lambda j: machine(*j), jobs))
        for name, bad, text in results:
            print("%-20s %s" % (name, "FAIL" if bad else "PASS"))
            if bad:
                failed += 1
                print("  " + "\n  ".join(bad))
                print("    | " + "\n    | ".join(text.splitlines()[-25:]))
        sys.exit(1 if failed else 0)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
