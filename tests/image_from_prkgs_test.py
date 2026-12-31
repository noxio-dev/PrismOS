#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
A PrismOS disk made of packages only, as an installer does, without compiling:
tools/prkgimage.py makes it from a repository, and it boots here, BIOS and UEFI.

    tests/image_from_prkgs_test.py REPOSITORY PUBLIC_KEY [qemu [ovmf_code ovmf_vars]]

REPOSITORY is a directory (build/prkgs) or https://...  Two disks: `base` alone,
which must start, have its network, prkg and every library; then all the
packages, with XFCE on the screen.
"""
import contextlib
import io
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

REPO = os.path.dirname(HERE)
sys.path.insert(0, os.path.join(REPO, "tools"))
import prkgimage                                     # noqa: E402

# typed: the words it prints are not in it
ASK = {"base": 'prkg check && echo "packages: go"od; curl --version | head -1; python3 -c "import json; print(6*7)"; '
               'echo "up as $(id -u), net $(lsmod | grep -c e1000)"\r',
       "all": 'sleep 25; for p in Xorg xfwm4 xfce4-panel xfdesktop; do pidof $p >/dev/null && echo "$p is" up; done; '
              'prkg check && echo "packages: go"od; echo "up as $(id -u), net $(lsmod | grep -c e1000)"\r'}
WANT = {"base": ["packages: good", "up as 0, net 1", "10.0.2.15 from DHCP", "curl 8", "42"],
        "all": ["packages: good", "up as 0, net 1", "10.0.2.15 from DHCP", "Xorg is up", "xfwm4 is up",
                "xfce4-panel is up", "xfdesktop is up"]}


def missing_libraries(root):
    """Programs that name a library that is not there."""
    have, want = set(os.listdir(os.path.join(root, "usr/lib"))), {}
    readelf = os.path.join(REPO, "build/toolchain/usr/bin/x86_64-prismos-readelf")
    for top, _, names in os.walk(root):
        for n in names:
            p = os.path.join(top, n)
            if os.path.isfile(p) and not os.path.islink(p):
                with open(p, "rb") as f:
                    if f.read(4) != b"\x7fELF":
                        continue
                out = subprocess.run([readelf, "-dW", p], capture_output=True, text=True).stdout
                for lib in set(re.findall(r"\(NEEDED\).*\[(.+)\]", out)) - have:
                    want.setdefault(lib, []).append(os.path.relpath(p, root))
    return want


def make(tmp, name, repo, key, packages):
    root, image = os.path.join(tmp, name), os.path.join(tmp, name + ".img")
    prkgimage.fill(root, packages, repo + " " + key)
    lost = missing_libraries(root)
    print("%s: %d packages, libraries that are missing: %s" % (
        name, len(os.listdir(os.path.join(root, "var/lib/prkg/installed"))), lost or "none"), flush=True)
    if lost:
        sys.exit("\nFAIL: %s names libraries in no package" % name)

    # for this test: the console on the serial line, nobody to answer the menus
    with open(os.path.join(root, "boot/loader.conf"), "a") as f:
        f.write('\nkernel_options="-v"\n')
    with open(os.path.join(root, "etc/keyboard-setup"), "w") as f:
        f.write("#!/bin/sh\nexit 0\n")
    prkgimage.image(root, image, 256)
    shutil.rmtree(root)
    return image


def main():
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    repo, key = sys.argv[1], sys.argv[2]
    if not repo.startswith("http"):
        repo = os.path.abspath(repo)
    qemu = sys.argv[3] if len(sys.argv) > 3 else "qemu-system-x86_64"
    with tempfile.TemporaryDirectory(dir=os.path.join(REPO, "build"), prefix="from-prkgs.") as tmp:  # GiBs: not /tmp
        images = {"base": make(tmp, "base", repo, key, ["base"]), "all": make(tmp, "all", repo, key, ())}

        def boot(kind):
            name, firmware = kind
            more = []
            if firmware == "uefi":
                nvram = os.path.join(tmp, name + ".fd")
                shutil.copy(sys.argv[5], nvram)
                more = ["-drive", "if=pflash,format=raw,readonly=on,file=" + sys.argv[4],
                        "-drive", "if=pflash,format=raw,file=" + nvram]
            with contextlib.redirect_stdout(io.StringIO()):
                return run_vm([qemu] + kvm_flags() + [
                    "-snapshot", "-m", "1024M", "-smp", "2", "-display", "none", "-no-reboot",
                    "-chardev", "stdio,id=ser,signal=off", "-serial", "chardev:ser", "-device", "ahci,id=ahci0",
                    "-drive", "id=boot,file=%s,format=raw,if=none" % images[name],
                    "-device", "ide-hd,drive=boot,bus=ahci0.0", *more], [(SHELL_PROMPT, ASK[name], 4)],
                    WANT[name], 150, autologin=True)

        kinds = [(n, f) for n in images for f in ("bios", "uefi")[:2 if len(sys.argv) > 5 else 1]]
        bad = 0
        for kind in kinds:
            text, missing = boot(kind)
            print("%s, %s: %s" % (*kind, "FAIL, no " + ", ".join(missing) if missing else "boots, " + ", ".join(WANT[kind[0]])),
                  flush=True)
            if missing:
                print(text[-6000:])
            bad += bool(missing)
        if bad:
            sys.exit("\nFAIL: PrismOS from its packages")
    print("\nPrismOS starts from its packages alone")


if __name__ == "__main__":
    main()
