#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
Build tests/bigmap.rs, a program of a few hundred MiB, with the PrismOS rustc
and run it in the dev image under QEMU with the kernel of build/kernel.

    tests/bigmap_test.py build/prismos-dev.img [qemu]
"""
import os
import re
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from boot_test import run_vm                         # noqa: E402
from dev_test import SHELL_PROMPT, verbose_variant   # noqa: E402
from qemu_common import kvm_flags                    # noqa: E402

BIG = 100 << 20


def program(build):
    rust = os.path.join(build, "rustc-out", "bin")
    with tempfile.TemporaryDirectory(dir=build) as tmp:
        big, out = os.path.join(tmp, "big"), os.path.join(tmp, "bigmap")
        with open(big, "wb") as f:
            page = bytes(i % 251 for i in range(4096 + 251))
            for p in range(BIG // 4096):
                base, i = p * 31, p * 4096 % 251
                add = bytes((b + base) & 255 for b in range(256))
                f.write(page[i:i + 4096].translate(add))
        subprocess.run([os.path.join(rust, "rustc"), "--target", "x86_64-unknown-prismos",
                        "--edition", "2021", "-O", "-C", "strip=debuginfo", "-C", "codegen-units=1",
                        "-C", "linker=" + os.path.join(rust, "prism-rustc-ld"),
                        "-o", out, os.path.join(HERE, "bigmap.rs")],
                       env=dict(os.environ, BIG=big), check=True)
        with open(out, "rb") as f:
            return f.read()


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    build = os.path.dirname(os.path.abspath(sys.argv[1]))
    with open(os.path.join(build, "kernel"), "rb") as f:
        kernel = f.read()
    image = verbose_variant(build, int(os.environ.get("DEV_ROOT_SIZE", "2048")),
                            {"usr/bin/bigmap": program(build), "boot/kernel/kernel": kernel})
    qemu = sys.argv[2] if len(sys.argv) > 2 else "qemu-system-x86_64"
    cmd = [qemu] + kvm_flags() + [
        "-snapshot", "-m", "512M", "-smp", "2", "-display", "none", "-no-reboot",
        "-chardev", "stdio,id=ser,signal=off", "-serial", "chardev:ser",
        "-device", "ahci,id=ahci0",
        "-drive", "id=boot,file=%s,format=raw,if=none" % image,
        "-device", "ide-hd,drive=boot,bus=ahci0.0"]
    # Twice: the second run finds the program in the file cache.
    text, missing = run_vm(cmd, [(SHELL_PROMPT, "time bigmap; time bigmap; echo END_$((40+2))\r", 1)],
                           ["END_42"], 120, autologin=True)
    done = re.findall(r"bigmap: (\d+) of (\d+) passed", text)
    if missing or len(done) != 2 or any(a != b for a, b in done):
        print("\nFAIL: bigmap", done or "did not finish")
        sys.exit(1)
    print("\nbigmap: %s of %s passed, twice" % done[0])


if __name__ == "__main__":
    main()
