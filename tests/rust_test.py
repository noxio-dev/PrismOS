#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
Boot the dev image under QEMU and run build/rustc-out/rusttest in it, a Rust
program that exercises what std asks of PrismOS (usr/ports/rustc/rusttest).

    tests/rust_test.py build/prismos-dev.img [qemu]
"""
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from boot_test import run_vm                         # noqa: E402
from dev_test import SHELL_PROMPT, verbose_variant   # noqa: E402
from qemu_common import kvm_flags                    # noqa: E402


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    build = os.path.dirname(os.path.abspath(sys.argv[1]))
    with open(os.path.join(build, "rustc-out", "rusttest"), "rb") as f:
        program = f.read()
    image = verbose_variant(build, int(os.environ.get("DEV_ROOT_SIZE", "2048")),
                            {"usr/bin/rusttest": program})
    qemu = sys.argv[2] if len(sys.argv) > 2 else "qemu-system-x86_64"
    cmd = [qemu] + kvm_flags() + [
        "-snapshot", "-m", "512M", "-smp", "2", "-display", "none", "-no-reboot",
        "-chardev", "stdio,id=ser,signal=off", "-serial", "chardev:ser",
        "-device", "ahci,id=ahci0",
        "-drive", "id=boot,file=%s,format=raw,if=none" % image,
        "-device", "ide-hd,drive=boot,bus=ahci0.0"]
    # The typed command shows on the console: END_42 is only in its output.
    text, missing = run_vm(cmd, [(SHELL_PROMPT, "rusttest; echo END_$((40+2)) status $?\r", 1)],
                           ["END_42"], 90, autologin=True)
    done = re.search(r"rusttest: (\d+) of (\d+) passed", text)
    if missing or not done or done[1] != done[2]:
        print("\nFAIL: rusttest", done[0] if done else "did not finish")
        sys.exit(1)
    print("\n" + done[0])


if __name__ == "__main__":
    main()
