# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
A machine with the packages of build/prkgs-root (`make prkgimage`), other trees
over them, and the kernel of build/kernel: for the tests that need more than the
dev image has.
"""
import os
import shutil
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(HERE)
BUILD = os.path.join(REPO, "build")
sys.path[:0] = [HERE, os.path.join(REPO, "tools")]
import prkgimage                                     # noqa: E402
from boot_test import run_vm                         # noqa: E402
from dev_test import SHELL_PROMPT                    # noqa: E402
from qemu_common import kvm_flags                    # noqa: E402


def run(tmp, trees, script, files, end, qemu="qemu-system-x86_64", memory="2048M", timeout=300, more=(), reboots=0):
    """Boot it, run the script until it prints `end`; the text, and what was
    missing.  With `reboots` it keeps the packages' kernel, and the script runs
    again after each.  `tmp` is a directory for the image: GiBs, not in /tmp."""
    root, image = os.path.join(tmp, "root"), os.path.join(tmp, "image")
    os.mkdir(root)
    for tree in (os.path.join(BUILD, "prkgs-root"), *trees):
        if not os.path.isdir(tree):
            sys.exit("no " + tree)
        subprocess.run(["cp", "-a", "--reflink=auto", tree + "/.", root], check=True)
    if not reboots:
        shutil.copy(os.path.join(BUILD, "kernel"), os.path.join(root, "boot/kernel/kernel"))
    files = {**files, "usr/bin/testrun": script, "etc/keyboard-setup": "#!/bin/sh\nexit 0\n"}
    for name, text in files.items():
        with open(os.path.join(root, name), "w") as f:
            f.write(text)
        os.chmod(os.path.join(root, name), 0o755)
    with open(os.path.join(root, "boot/loader.conf"), "a") as f:
        f.write('\nkernel_options="-v"\n')
    prkgimage.image(root, image, 512)
    shutil.rmtree(root)
    return run_vm([qemu] + kvm_flags() + [
        "-snapshot", "-m", memory, "-smp", "2", "-display", "none", *([] if reboots else ["-no-reboot"]),
        "-chardev", "stdio,id=ser,signal=off", "-serial", "chardev:ser", "-device", "ahci,id=ahci0",
        "-drive", "id=boot,file=%s,format=raw,if=none" % image, "-device", "ide-hd,drive=boot,bus=ahci0.0", *more],
        [(SHELL_PROMPT, "testrun\r", 4), *(("Welcome to PrismOS.", "testrun\r", 4, n + 2) for n in range(reboots))], [end], timeout, autologin=True)
