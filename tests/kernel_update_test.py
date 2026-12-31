#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
prkg replaces the kernel, on PrismOS under QEMU, from a signed web repository:

  1. the new kernel starts, the one before is in /boot/kernel.old;
  2. the boot menu starts that one, which loads its own modules;
  3. a package signed with another key does not reach /boot;
  4. a kernel that does not load, though signed: the loader takes the previous
     one by itself, and prkg then installs a good one without losing it.

    tests/kernel_update_test.py build/prismos-dev.img [qemu]     (after make selfbuildtest)
"""
import functools
import glob
import http.server
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from rustc_test import run                           # noqa: E402

REPO = os.path.dirname(HERE)
SCRIPT = """#!/bin/sh
cd /root; n=$(($(cat stage 2>/dev/null || echo 0) + 1)); echo $n > stage
sleep 4
echo "boot $n: $(uname -v) | $(cat /proc/cmdline) | net $(lsmod | grep -c e1000)"
ls /boot/kernel.old 2>/dev/null | tr '\\n' ' '; echo
web() { echo "repo http://10.0.2.2:@PORT@/$1 @KEY@" > /etc/prkg.conf; prkg update; }
case $n in
1) web good && prkg install --overwrite kernel
   prkg remove kernel;;
2) ;;
3) ;;
4) web forged && echo "forged: TAKEN"; web broken && prkg install kernel;;
5) web fixed && prkg install kernel; prkg check kernel && echo "kernel: checked";;
6) echo "update: the end"; exit;;
esac
sync; reboot; sleep 60
"""


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    build = os.path.dirname(os.path.abspath(sys.argv[1]))
    prkg = [sys.executable, os.path.join(REPO, "tools", "prkg.py")]
    made = os.path.join(build, "selfbuild")
    version, = os.listdir(os.path.join(build, "root-dev/usr/lib/modules"))

    with tempfile.TemporaryDirectory(dir=build) as tmp:
        def repository(name, release, key, kernel=None):
            tree = os.path.join(tmp, "tree-" + name)
            os.makedirs(os.path.join(tree, "boot/kernel"))
            os.makedirs(os.path.join(tree, "usr/lib/modules", version))
            for f in glob.glob(made + "/*.kmod"):
                shutil.copy(f, os.path.join(tree, "usr/lib/modules", version))
            to = os.path.join(tree, "boot/kernel/kernel")
            if kernel is None:
                shutil.copy(made + "/kernel", to)
            else:
                with open(to, "wb") as f:
                    f.write(kernel)
            subprocess.run(prkg + ["build", tree, "--name", "kernel", "--version", "%s-%d" % (version, release),
                                   "-o", os.path.join(tmp, name)], check=True)
            subprocess.run(prkg + ["index", os.path.join(tmp, name), "--key", key], check=True)

        key, other = os.path.join(tmp, "key"), os.path.join(tmp, "other")
        public = subprocess.run(prkg + ["keygen", key], check=True, capture_output=True, text=True).stdout.strip()
        subprocess.run(prkg + ["keygen", other], check=True, stdout=subprocess.DEVNULL)
        repository("good", 11, key)
        repository("forged", 12, other)
        repository("broken", 13, key, b"\x7fELF" + bytes(1 << 20))
        repository("fixed", 14, key)
        with open(made + "/kernel", "rb") as f:
            new = re.search(rb"#\d+ \w{3}, \d+ \w{3} \d{4} \d\d:\d\d:\d\d", f.read())[0].decode()

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), functools.partial(
            http.server.SimpleHTTPRequestHandler, directory=tmp))
        threading.Thread(target=server.serve_forever, daemon=True).start()
        files = {"boot/loader.conf": 'kernel_options="-v"\nloader_gfx="NO"\nautoboot_delay="3"\n'}
        for f in glob.glob(os.path.join(REPO, "sys/boot/lua/*.lua")):
            files["boot/lua/" + os.path.basename(f)] = open(f, "rb").read()
        files["usr/bin/prkg"] = open(os.path.join(REPO, "tools/prkg.py"), "rb").read()
        kmod = os.path.join(build, "selfbase/pkgs/pkg-root/usr/bin/kmod")
        files["usr/bin/kmod"] = open(kmod if os.path.exists(kmod) else os.path.join(build, "pkg-out/kmod"), "rb").read()
        os.environ.setdefault("TEST_TIMEOUT", "300")
        text, missing = run(sys.argv, "ninja", SCRIPT.replace("@PORT@", str(server.server_port)).replace("@KEY@", public),
                            files, "update: the end", steps=[
            ("Welcome to PrismOS.", "rustcrun\r", 1, 2),
            ("Boot previous kernel", "99", 1, 2),       # the third start; the first key stops the countdown
            *(("Welcome to PrismOS.", "rustcrun\r", 1, n) for n in (3, 4, 5, 6))])
        server.shutdown()
    boots = {int(n): (v, line, net) for n, v, line, net in
             re.findall(r"boot (\d): ([^|]*) \| ([^|]*) \| net (\d)", text)}
    old = "modules=/boot/kernel.old"
    checks = {
        "every start": not missing and sorted(boots) == [1, 2, 3, 4, 5, 6],
        "kernel cannot be removed": "does not start without it" in text,
        "the new kernel starts": boots.get(2, ("",))[0].startswith(new) and old not in boots[2][1],
        "the menu starts the previous one": 3 in boots and boots[3][0] == boots[1][0] and old in boots[3][1],
        "with its modules": 3 in boots and boots[3][2] == "1",
        "then the new one again": boots.get(4, ("",))[0].startswith(new) and old not in boots[4][1],
        "a forged list is refused": "WRONG SIGNATURE" in text and "forged: TAKEN" not in text,
        "a broken kernel: the previous one starts": "trying the previous one" in text
                                                    and boots.get(5, ("",))[0].startswith(new) and old in boots[5][1],
        "the good one is not lost": "/boot/kernel.old stays" in text and "kernel: checked" in text,
        "the repaired one starts": boots.get(6, ("",))[0].startswith(new) and old not in boots[6][1],
    }
    print()
    for name, ok in checks.items():
        print("%-45s %s" % (name, "ok" if ok else "FAIL"))
    if not all(checks.values()):
        sys.exit("\nFAIL: the update of the kernel")


if __name__ == "__main__":
    main()
