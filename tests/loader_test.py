#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
The boot loader on its own, BIOS and UEFI at once: from the picker to the
prompt (Esc), files, memory map, display modes, Lua (numbers, errors, which go
through setjmp), then the kernel must start and see the machine.  The disk only
holds /boot, so this takes seconds.  PRISM_KVM=0: without KVM.

    tests/loader_test.py <dir> [kernel [qemu [ovmf_code ovmf_vars]]]

<dir> has boot0.bin, boot1.bin, loader.bin and loader.efi (build, or the ones
built on PrismOS).
"""
import os
import re
import select
import shutil
import subprocess
import sys
import tempfile
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from qemu_common import kvm_flags                    # noqa: E402

REPO = os.path.dirname(HERE)
# (typed at the prompt, expected in its answer)
LINES = [
    ("version", "Lua 5."),
    ("ls /boot", "kernel"),
    ("lsmem", "usable"),
    ("set colour=blue", ""),
    ("show colour", "blue"),
    ("kms modes", "x"),
    ('lua print("R"..1, ("%.14g %g %.3f %5d|%-4s|%x"):format(2^0.5, 1/3, -12345.6789, 42, "ab", 48879))',
     "R1\t1.4142135623731 0.333333 -12345.679    42|ab  |beef"),
    ('lua print("R"..2, 7//-2, -7%3, 5.5%-2, 1<<62, math.maxinteger, math.mininteger, 2^63, 1e300*1e10)',
     "R2\t-4\t2\t-0.5\t4611686018427387904\t9223372036854775807\t-9223372036854775808"
     "\t9.2233720368548e+18\tinf"),
    ('lua print("R"..3, math.sin(1), math.cos(1), math.exp(1), math.log(10), math.sqrt(2), math.floor(-2.5))',
     "R3\t0.8414709848079\t0.54030230586814\t2.718281828459\t2.302585092994\t1.4142135623731\t-3"),
    ('lua print("R"..4, pcall(error, "caught")) print("R"..5, pcall(function() local t return t.x end))',
     "R4\tfalse\tcaught"),
    ("lua local t={} for i=1,2000 do t[i]=(i*7919)%2003 end table.sort(t) "
     'print("R"..6, t[1], t[2000], #table.concat(t))', "R6\t1\t2002\t"),
    ("lua local s=0 for i=1,300 do s=s+select(2,pcall(error,i)) end "
     'print("R"..7, s, tostring(0.1), tonumber("0x1p4"), tonumber("1e-3"))',
     "R7\t45150\t0.1\t16.0\t0.001"),
    ("lua error('stop here')", "stop here"),
    ("nonsense", "unknown command 'nonsense'"),
]
BOOTED = ["Mounting /: disk 0 partition 3"]


def plain(text):
    """without escapes; the UEFI console moves the cursor instead of printing
    newlines and tabs, so blanks are all alike"""
    text = re.sub(r"\x1b\[[0-9;]*H", " ", text)
    return re.sub(r"\s+", " ", re.sub(r"\x1b\[[0-9;?=]*[A-Za-z]", "", text))


class Machine(threading.Thread):
    def __init__(self, name, cmd):
        super().__init__()
        self.name_, self.cmd = name, cmd
        self.out, self.bad = "", []

    def wait(self, want, start, limit=20):
        end = time.time() + limit
        while time.time() < end:
            if want in plain(self.out[start:]):
                return True
            if select.select([self.p.stdout], [], [], 0.1)[0]:
                chunk = os.read(self.p.stdout.fileno(), 65536)
                if not chunk:
                    return False
                self.out += chunk.decode("latin-1")
        return False

    def type(self, text):
        """key by key, each once the last one's echo is there: the serial
        port's FIFO is short and the prompt redraws its line every time"""
        for c in text:
            at = len(self.out)
            self.p.stdin.write(c.encode())
            self.p.stdin.flush()
            end = time.time() + 2
            while len(self.out) == at and time.time() < end:
                self.wait("\0", at, 0.002)
            self.wait("\0", at, 0.002)

    def run(self):
        self.p = subprocess.Popen(self.cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  stderr=subprocess.STDOUT)
        try:
            self.drive()
        finally:
            self.p.kill()
            self.p.wait()

    def drive(self):
        if not self.wait("Esc for the text menu", 0, 60):
            return self.bad.append("no boot picker")
        self.type("\x1b")
        if not self.wait("Autoboot in", 0) and not self.wait("[Esc]", 0, 1):
            return self.bad.append("no text menu")
        self.type("\x1b")
        if not self.wait("OK ", 0):
            return self.bad.append("no prompt")
        for line, want in LINES:
            self.type(line)
            at = len(self.out)
            self.type("\r")
            done = self.wait_prompt(at)
            reply = plain(self.out[at:])
            if not done or " ".join(want.split()) not in reply:
                self.bad.append("%s: %r not in %r" % (line, want, reply[-300:]))
            if not done:
                return
        at = len(self.out)
        self.type("boot -v\r")
        for want in BOOTED:
            if not self.wait(want, at):
                self.bad.append("boot: no %r" % want)

    def wait_prompt(self, at):
        end = time.time() + 15
        while time.time() < end:
            # quiet for a moment: the UEFI console redraws in pieces
            seen = len(self.out)
            self.wait("\0", seen, 0.3)
            if len(self.out) == seen and plain(self.out[at:]).endswith(" OK "):
                return True
        return False


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    where = sys.argv[1]
    kernel = sys.argv[2] if len(sys.argv) > 2 else os.path.join(REPO, "build", "kernel")
    qemu = sys.argv[3] if len(sys.argv) > 3 else "qemu-system-x86_64"
    ovmf = sys.argv[4:6]
    tmp = tempfile.mkdtemp(prefix="loader-test.")
    try:
        root, esp = os.path.join(tmp, "root"), os.path.join(tmp, "esp")
        shutil.copytree(os.path.join(REPO, "build", "root", "boot"), os.path.join(root, "boot"),
                        symlinks=True)
        shutil.copy(kernel, os.path.join(root, "boot", "kernel", "kernel"))
        # what mkimage.py insists on
        for d in ("usr/bin", "usr/sbin", "usr/lib", "dev", "etc", "tmp"):
            os.makedirs(os.path.join(root, d))
        for link, to in ("bin", "usr/bin"), ("sbin", "usr/sbin"), ("lib", "usr/lib"), \
                        ("lib64", "usr/lib"):
            os.symlink(to, os.path.join(root, link))
        for f in "bin/none", "lib/ld.so", "lib/libc.so":
            open(os.path.join(root, "usr", f), "w").close()
        os.makedirs(os.path.join(esp, "EFI", "BOOT"))
        shutil.copy(os.path.join(where, "loader.efi"),
                    os.path.join(esp, "EFI", "BOOT", "BOOTX64.EFI"))
        image = os.path.join(tmp, "disk.img")
        subprocess.run([sys.executable, os.path.join(REPO, "tools", "mkimage.py"),
                        "--boot0", os.path.join(where, "boot0.bin"),
                        "--boot1", os.path.join(where, "boot1.bin"),
                        "--loader", os.path.join(where, "loader.bin"),
                        "--esp-dir", esp, "--root-dir", root, "--root-size", "64",
                        "--swap-size", "0", "-o", image], check=True, stdout=subprocess.DEVNULL)
        base = [qemu] + kvm_flags() + [
            "-m", "512M", "-display", "none", "-no-reboot", "-snapshot",
            "-chardev", "stdio,id=ser,signal=off", "-serial", "chardev:ser",
            "-device", "ahci,id=ahci0", "-drive", "file=%s,format=raw,if=none,id=d" % image,
            "-device", "ide-hd,bus=ahci0.0,drive=d"]
        machines = [Machine("BIOS", base)]
        if len(ovmf) == 2 and all(map(os.path.exists, ovmf)):
            nvram = os.path.join(tmp, "vars.fd")
            shutil.copy(ovmf[1], nvram)
            machines.append(Machine("UEFI", base + [
                "-drive", "if=pflash,format=raw,readonly=on,file=" + ovmf[0],
                "-drive", "if=pflash,format=raw,file=" + nvram]))
        else:
            print("note: no OVMF, BIOS only")
        for m in machines:
            m.start()
        for m in machines:
            m.join()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    for m in machines:
        if os.environ.get("VERBOSE"):
            print("---- %s\n%s" % (m.name_, m.out))
        for b in m.bad:
            print("FAIL %s: %s" % (m.name_, b))
        print("loader, %s: %s" % (m.name_, "%d failed" % len(m.bad) if m.bad else
                                  "prompt, %d commands, kernel started" % len(LINES)))
    sys.exit(any(m.bad for m in machines))


if __name__ == "__main__":
    main()
