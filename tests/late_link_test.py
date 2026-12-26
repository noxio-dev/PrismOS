#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
A network card as on a real PC: behind a PCI Express bridge the firmware left
without the bus master bit, its cable plugged only after the boot, and no
hypervisor to be seen.  PrismOS must open the bridge, show no made-up address,
and have one from DHCP within seconds of the link.

    tests/late_link_test.py build/prismos-dev.img [qemu]
"""
import os
import re
import select
import socket
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from dev_test import verbose_variant   # noqa: E402

ECAM = 0xB0000000 + (4 << 15) + 4       # command register of 00:04.0


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    image = verbose_variant(os.path.dirname(os.path.abspath(sys.argv[1])),
                            int(os.environ.get("DEV_ROOT_SIZE", "2048")))
    qemu = sys.argv[2] if len(sys.argv) > 2 else "qemu-system-x86_64"
    if not os.access("/dev/kvm", os.R_OK | os.W_OK):
        sys.exit("needs /dev/kvm (to hide the hypervisor)")
    failed = False
    with tempfile.TemporaryDirectory() as tmp:
        mon = os.path.join(tmp, "mon")
        p = subprocess.Popen(
            [qemu, "-enable-kvm", "-cpu", "host,-hypervisor", "-machine", "q35", "-m", "768M", "-snapshot",
             "-display", "none", "-no-reboot", "-S",
             "-chardev", "stdio,id=ser,signal=off", "-serial", "chardev:ser",
             "-monitor", "unix:%s,server,nowait" % mon,
             "-device", "pcie-root-port,id=rp,bus=pcie.0,addr=4,chassis=1",
             "-netdev", "user,id=n0,net=192.168.77.0/24", "-device", "e1000e,netdev=n0,bus=rp,id=nic",
             "-drive", "id=d,file=%s,format=raw,if=none" % image, "-device", "ide-hd,drive=d,bus=ide.0"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        try:
            while not os.path.exists(mon) and p.poll() is None:
                time.sleep(0.1)
            time.sleep(0.2)
            m = socket.socket(socket.AF_UNIX)
            m.connect(mon)

            def hmp(cmd):
                m.sendall(cmd.encode() + b"\n")
                time.sleep(0.3)
                return m.recv(65536).decode(errors="replace")

            def command():
                # nothing there until the firmware has placed the PCI registers
                v = re.findall(r"%08x: 0x(\w+)" % ECAM, hmp("xp /1hx 0x%x" % ECAM))
                return int(v[-1], 16) if v else 0

            out = ""

            def wait(text, secs):
                nonlocal out
                end = time.time() + secs
                while text not in out and time.time() < end:
                    if select.select([p.stdout], [], [], 0.2)[0]:
                        out += os.read(p.stdout.fileno(), 65536).decode("latin-1")
                return text in out

            def check(name, ok):
                nonlocal failed
                failed |= not ok
                print("%s %s" % ("PASS" if ok else "FAIL", name))

            hmp("set_link nic off")
            hmp("cont")
            before = 0                  # as the firmware leaves it
            while not wait("login:", 0.1) and len(out) < 20000 and p.poll() is None:
                c = command()
                if c & 4:
                    break
                before = c
            check("booted without a cable", wait("login:", 60) and "link down" in out)
            check("no made-up address", "10.0.2.15" not in out and "Attaching net: e1000 0.0.0.0" in out)
            check("the bridge lets the card through (command %x, then %x)" % (before, command()),
                  before & 6 == 2 and command() & 6 == 6)
            time.sleep(10)
            hmp("set_link nic on")
            t = time.time()
            ok = wait("net0: 192.168.77.15 from DHCP", 10)
            check("an address %.1f s after the cable" % (time.time() - t), ok and time.time() - t < 3)
            if failed:
                print("  | " + "\n  | ".join(out.splitlines()[-40:]))
        finally:
            p.kill()
            p.wait()
    failed |= not silent_network(qemu, image)
    sys.exit(failed)


def silent_network(qemu, image):
    """Nobody on the wire: the log says so, with what the card counted."""
    p = subprocess.Popen(
        [qemu, "-enable-kvm", "-m", "768M", "-snapshot", "-display", "none", "-no-reboot", "-serial", "stdio",
         "-monitor", "none", "-netdev", "hubport,id=n0,hubid=0", "-device", "rtl8139,netdev=n0",
         "-drive", "id=d,file=%s,format=raw,if=none" % image, "-device", "ahci,id=a", "-device", "ide-hd,drive=d,bus=a.0"],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    out, end = "", time.time() + 45
    want = re.compile(r"no answer from a DHCP server.*the card sent ([1-9]\d*) \(0 failed, 0 waiting\), received 0 for us", re.S)
    try:
        while not want.search(out) and time.time() < end:
            if select.select([p.stdout], [], [], 0.2)[0]:
                out += os.read(p.stdout.fileno(), 65536).decode("latin-1")
    finally:
        p.kill()
        p.wait()
    ok = bool(want.search(out))
    print("%s a silent network is reported, with the card's counters" % ("PASS" if ok else "FAIL"))
    print("  | " + "\n  | ".join(l for l in out.splitlines() if "r8169" in l or "net0" in l))
    return ok


if __name__ == "__main__":
    main()
