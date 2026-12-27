#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
PrismOS builds its own kernel: the working tree goes into the dev image, `make
kernel` runs there under QEMU, the machine reboots on the result, and the new
kernel must be the one that answers.  Takes minutes.
(sh usr/ports/rustc/build.sh stages rustc and cargo, make dev.)

    tests/kernel_on_prismos_test.py build/prismos-dev.img [qemu]
"""
import os
import re
import subprocess
import sys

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


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    names = subprocess.run(["git", "ls-files", "-co", "--exclude-standard", "-z"], cwd=REPO,
                           check=True, capture_output=True, text=True).stdout.split("\0")
    files = {}
    for n in filter(None, names):
        path = os.path.join(REPO, n)
        if os.path.isfile(path) and not os.path.islink(path):
            with open(path, "rb") as f:
                files["root/PrismOS/" + n] = f.read()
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
