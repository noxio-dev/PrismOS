#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
Boot the live ISO to its login prompt, in BIOS mode and (with OVMF) in UEFI
mode, next to the disk of an installed PrismOS that it must not pick.

    tests/iso_test.py build/prismos.iso [qemu [OVMF_CODE OVMF_VARS [DISK]]]
"""
import concurrent.futures
import contextlib
import io
import os
import shutil
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from boot_test import run_vm          # noqa: E402
from qemu_common import kept_awake, kvm_flags     # noqa: E402


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    iso, qemu, code, varstore, disk = (sys.argv[1:] + [""] * 5)[:5]
    with tempfile.TemporaryDirectory() as tmp:
        def boot(uefi):
            cmd = [qemu or "qemu-system-x86_64"] + kvm_flags() + [
                "-machine", "q35", "-m", "3G", "-display", "none", "-no-reboot", "-net", "none",
                "-chardev", "stdio,id=ser,signal=off", "-serial", "chardev:ser",
                "-cdrom", iso, "-boot", "d"]
            if uefi:
                shutil.copyfile(varstore, os.path.join(tmp, "vars"))
                cmd += ["-drive", "if=pflash,format=raw,readonly=on,file=" + code,
                        "-drive", "if=pflash,format=raw,file=" + os.path.join(tmp, "vars")]
            if os.path.exists(disk):
                cmd += ["-drive", "id=d,file=%s,format=raw,if=none,snapshot=on" % disk,
                        "-device", "nvme,serial=n0,drive=d"]
            with kept_awake(cmd, os.path.join(tmp, "mon%d" % uefi)):
                return run_vm(cmd, [], ["Mounting /: rootfs module", "prismos login:"], 180)

        modes = [False] + ([True] if code and varstore else [])
        with contextlib.redirect_stdout(io.StringIO()):
            with concurrent.futures.ThreadPoolExecutor(2) as pool:
                results = list(pool.map(boot, modes))
    for uefi, (text, missing) in zip(modes, results):
        print("%s ISO boot: %s" % ("UEFI" if uefi else "BIOS", "FAIL" if missing else "PASS"))
        if missing:
            print("  missing: %s\n%s" % (missing, text[-1500:]))
    sys.exit(any(m for _, m in results))


if __name__ == "__main__":
    main()
