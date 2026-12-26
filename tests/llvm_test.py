#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
Run build/llvm-prismos/llvmtest in the dev image under QEMU with the kernel of
build/kernel: LLVM compiles a program on PrismOS, PrismOS's ld links it, and
it runs.  (sh usr/ports/rustc/build.sh stage llvm, then stage llvmtest.)

    tests/llvm_test.py build/prismos-dev.img [qemu]
"""
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from boot_test import run_vm                         # noqa: E402
from dev_test import SHELL_PROMPT, verbose_variant   # noqa: E402
from qemu_common import kvm_flags                    # noqa: E402

# Written to a script: the expected words must not be in what is typed.
SCRIPT = """#!/bin/sh
cd /tmp
G=$(echo /usr/lib/gcc/x86_64-prismos/*)
n=0
while [ $n -lt 5 ]; do
  rm -f work.o main.o out
  time llvmtest /tmp || break
  ld -m elf_x86_64 -pie --no-dynamic-linker -z separate-code \\
    -z max-page-size=4096 -z noexecstack -z norelro -e _start -o out \\
    /usr/lib/Scrt1.o /usr/lib/crti.o $G/crtbeginS.o main.o work.o \\
    --start-group /usr/lib/libc.a $G/libgcc.a --end-group \\
    $G/crtendS.o /usr/lib/crtn.o || break
  ./out || break
  n=$((n+1))
done
grep -E 'MemFree|OomKills' /proc/meminfo
echo "llvm rounds: $n"
"""
OUTPUT = "compiled by LLVM on PrismOS: 332833500 41604187.500"


def read(path):
    with open(path, "rb") as f:
        return f.read()


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    build = os.path.dirname(os.path.abspath(sys.argv[1]))
    image = verbose_variant(build, int(os.environ.get("DEV_ROOT_SIZE", "2048")), {
        "usr/bin/llvmtest": read(os.path.join(build, "llvm-prismos", "llvmtest")),
        "usr/bin/llvmrun": SCRIPT,
        "boot/kernel/kernel": read(os.path.join(build, "kernel"))})
    qemu = sys.argv[2] if len(sys.argv) > 2 else "qemu-system-x86_64"
    cmd = [qemu] + kvm_flags() + [
        "-snapshot", "-m", "1024M", "-smp", "2", "-display", "none", "-no-reboot",
        "-chardev", "stdio,id=ser,signal=off", "-serial", "chardev:ser",
        "-device", "ahci,id=ahci0",
        "-drive", "id=boot,file=%s,format=raw,if=none" % image,
        "-device", "ide-hd,drive=boot,bus=ahci0.0"]
    text, missing = run_vm(cmd, [(SHELL_PROMPT, "llvmrun\r", 1)],
                           ["llvm rounds: "], 90, autologin=True)
    n = text.count(OUTPUT)
    if missing or n != 5:
        print("\nFAIL: llvm, %d of 5 rounds" % n)
        sys.exit(1)
    print("\nllvm: 5 of 5 rounds passed")


if __name__ == "__main__":
    main()
