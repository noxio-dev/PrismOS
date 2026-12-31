#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
Compile tests/jvm_needs.c and run it on PrismOS, on the kernel of build/kernel.

    tests/jvm_needs_test.py build/prismos-dev.img [qemu]
"""
import os
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from rustc_test import run                           # noqa: E402


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    build = os.path.dirname(os.path.abspath(sys.argv[1]))
    with tempfile.TemporaryDirectory(dir=build) as tmp:
        exe = os.path.join(tmp, "jvm_needs")
        subprocess.run([os.path.join(build, "toolchain/usr/bin/x86_64-prismos-gcc"), "-O1", "-Wall", "-fPIE", "-pie", "-pthread",
                        "-o", exe, os.path.join(HERE, "jvm_needs.c")], check=True)
        files = {"usr/bin/jvm_needs": open(exe, "rb").read(),
                 "boot/kernel/kernel": open(os.path.join(build, "kernel"), "rb").read()}
    os.environ.setdefault("TEST_TIMEOUT", "120")
    text, missing = run(sys.argv, "ninja", "#!/bin/sh\njvm_needs\necho \"jvm: the end\"\n", files, "jvm: the end")
    if missing or "jvm_needs: 0 failed" not in text:
        sys.exit("\nFAIL: what a JVM needs")


if __name__ == "__main__":
    main()
