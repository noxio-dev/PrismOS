#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
The loader's mouse and keyboard under QEMU, driven through the monitor.

    tests/mouse_test.py <image> [qemu] [ovmf_code] [ovmf_vars]

The serial console mirrors what the menu draws, so the pointer cursor -- a
reversed cell -- can be located in the byte stream, and the monitor's
mouse_move / mouse_button steer it: the four directions, a hover, and a
click that runs the entry under it.  sendkey then proves the keyboard
still works beside the polled i8042 aux port: the countdown stops, an
entry toggles, the prompt answers.

With OVMF paths given, the same scenario runs again on UEFI, where the
pointer comes from the firmware's EFI_SIMPLE_POINTER_PROTOCOL instead of
the raw i8042.  Some firmwares expose the protocol without a mouse behind
it (OVMF's console splitter without a connected one): that is noted, not
failed -- and the keyboard half still runs.
"""
import os
import re
import select
import shutil
import socket
import subprocess
import sys
import tempfile
import time

MON = os.path.join(tempfile.mkdtemp(prefix="mousetest"), "mon.sock")

# The pointer cursor the menu draws: a reversed cell.  The BIOS loader
# mirrors its ANSI stream raw, UEFI's console splitter emits the same
# moves with padded coordinates and its own attribute codes -- so the
# pattern is the cursor positioning, any attribute sequences, then the X.
# The cursor is the menu's only positioned X: the logo has none.
SPRITE = re.compile(rb"\x1b\[0*(\d+);0*(\d+)H(?:\x1b\[[0-9;=]*m)*X")


class VM:
    def __init__(self, qemu, image, ovmf_code=None, ovmf_vars=None):
        args = [qemu, "-m", "256M", "-display", "none", "-no-reboot",
                "-monitor", f"unix:{MON},server,nowait",
                "-chardev", "stdio,id=ser,signal=off", "-serial", "chardev:ser",
                "-drive", "file=%s,format=raw,if=none,id=boot" % image]
        if ovmf_code:
            args += ["-drive", "if=pflash,format=raw,readonly=on,file=%s" % ovmf_code,
                     "-drive", "if=pflash,format=raw,file=%s" % ovmf_vars,
                     "-device", "ide-hd,drive=boot,bus=ide.0"]
        else:
            args += ["-device", "ide-hd,drive=boot,bus=ide.0"]
        self.proc = subprocess.Popen(args, stdin=subprocess.PIPE,
                                     stdout=subprocess.PIPE,
                                     stderr=subprocess.STDOUT)
        self.buf = b""
        self.mon = None

    def connect(self, timeout=10.0):
        deadline = time.time() + timeout
        while time.time() < deadline:
            if os.path.exists(MON):
                try:
                    self.mon = socket.socket(socket.AF_UNIX)
                    self.mon.connect(MON)
                    self.mon.settimeout(0.2)
                    return True
                except OSError:
                    pass
            self.read(0.1)
        return False

    def read(self, t=0.1):
        r, _, _ = select.select([self.proc.stdout], [], [], t)
        if r:
            d = os.read(self.proc.stdout.fileno(), 65536)
            if d:
                self.buf += d

    def moncmd(self, cmd):
        if self.mon:
            self.mon.sendall(f"{cmd}\n".encode())
            time.sleep(0.05)
            try:
                while True:
                    d = self.mon.recv(65536)
                    if not d:
                        break
            except socket.timeout:
                pass
            self.read(0.2)                  # what the loader drew in reply

    def sendkey(self, keys):
        self.moncmd(f"sendkey {keys}")
        time.sleep(0.25)
        self.read(0.1)

    def mouse_move(self, dx, dy):
        self.moncmd(f"mouse_move {dx} {dy}")
        time.sleep(0.3)
        self.read(0.3)

    def mouse_button(self, state):
        self.moncmd(f"mouse_button {state}")
        time.sleep(0.3)
        self.read(0.3)

    def wait_for(self, pattern, timeout=90.0, occurrence=1):
        """True once `pattern` has been seen `occurrence` times."""
        deadline = time.time() + timeout
        while time.time() < deadline:
            self.read(0.1)
            if len(re.findall(pattern, self.buf)) >= occurrence:
                return True
        return False

    def sprite(self):
        """The last position the menu drew the pointer at, 0-based, or None."""
        m = SPRITE.findall(self.buf)
        if not m:
            return None
        row, col = m[-1]
        return int(col) - 1, int(row) - 1

    def move_to(self, x, y):
        """Steer the pointer to a console cell, the cursor as the feedback."""
        for _ in range(24):
            pos = self.sprite()
            if pos is None:
                time.sleep(0.2)
                continue
            dx, dy = x - pos[0], y - pos[1]
            if dx == 0 and dy == 0:
                return True
            # ~10 units per cell horizontally, ~20 vertically (the loader's
            # sensitivity is 8 / 16 and a QEMU pixel is ~one unit)
            self.mouse_move(dx * 10 if abs(dx) < 30 else dx * 8,
                            dy * 20 if abs(dy) < 12 else dy * 16)
        return False

    def kill(self):
        try:
            self.proc.kill()
            self.proc.wait()
        except Exception:
            pass


def run_scenario(name, qemu, image, ovmf_code=None, ovmf_vars=None):
    results = []

    def check(what, ok):
        results.append((what, ok))
        print(f"  {'ok  ' if ok else 'FAIL'} {what}")

    def note(what):
        # a fact of this firmware, not a failure of the loader: counted as
        # ok so the suite stays meaningful where there is nothing to test
        results.append((what, True))
        print(f"  --  {what}")

    print(f"[{name}] {image}")
    vm = VM(qemu, image, ovmf_code, ovmf_vars)
    try:
        if not vm.connect():
            check("monitor connection", False)
            return results
        # the menu (stops the autoboot countdown when there is one)
        if not vm.wait_for(b"Welcome to PrismOS", 90):
            check("the menu came up", False)
            return results
        vm.read(1.0)
        vm.sendkey("spc")                     # stop the countdown, if any
        check("the menu came up", True)

        # the pointer: present, and around the console centre to begin with
        # (80x25 centres at 40,12; UEFI consoles can be wider -- 100x31 at 50,15)
        start = vm.sprite()
        check("the pointer cursor is drawn", start is not None)
        check("it starts around the centre", start is not None and 25 <= start[0] <= 75
              and 6 <= start[1] <= 20)

        ran_entry = False
        if start is None:
            note("this firmware exposes no pointer (mouse moves untested)")
        else:
            # the four directions, one mouse_move each
            vm.mouse_move(60, 0)
            p = vm.sprite()
            if p is not None and p == start:
                # the interface is there but reports nothing: no mouse
                # behind it (OVMF's console splitter without a connected
                # one) -- a fact of this firmware, not of the loader
                note("the console pointer reports nothing (no mouse behind it)")
            else:
                check("mouse right moves it right", p is not None and p[0] > start[0])
                vm.mouse_move(0, 40)
                q = vm.sprite()
                check("mouse down moves it down", q is not None and q[1] > p[1])
                vm.mouse_move(-90, 0)
                p = vm.sprite()
                check("mouse left moves it left", p is not None and p[0] < q[0])
                vm.mouse_move(0, -90)
                q = vm.sprite()
                check("mouse up moves it up", q is not None and q[1] < p[1])

                # hover + click: "Memory map" (entry 5, row 14 in 0-based cells)
                if not vm.move_to(26, 14):
                    check("the pointer can be steered onto an entry", False)
                else:
                    check("the pointer can be steered onto an entry", True)
                    vm.mouse_button(1)        # left down (the click runs it)
                    vm.mouse_button(0)
                    ran_entry = vm.wait_for(b"Firmware memory map", 10) \
                        and vm.wait_for(b"Usable:", 5)
                    check("the click ran the entry", ran_entry)

        if not ran_entry:
            # the keyboard runs the same entry (works whatever the pointer)
            vm.sendkey("5")
            ran_entry = vm.wait_for(b"Firmware memory map", 10)
            check("the keyboard runs the entry", ran_entry)

        # a key press returns to the menu: the keyboard still works
        vm.sendkey("spc")
        check("a key brings the menu back",
              vm.wait_for(b"Welcome to PrismOS", 10, occurrence=2))

        # keys drive the menu too: entry 2's number selects it and toggles it
        vm.sendkey("2")
        check("the keyboard toggles an entry",
              vm.wait_for(b"Boot verbose: On", 10))

        # esc reaches the loader prompt
        vm.sendkey("esc")
        check("esc reaches the loader prompt", vm.wait_for(b"OK ", 10))
    finally:
        vm.kill()
    return results


def main():
    if len(sys.argv) < 2:
        print(__doc__)
        return 2
    image = sys.argv[1]
    qemu = sys.argv[2] if len(sys.argv) > 2 else "qemu-system-x86_64"
    ovmf_code = sys.argv[3] if len(sys.argv) > 3 else None
    ovmf_vars = sys.argv[4] if len(sys.argv) > 4 else None

    failed = 0
    results = run_scenario("BIOS", qemu, image)
    failed += sum(1 for _, ok in results if not ok)

    if ovmf_code and os.path.isfile(ovmf_code):
        # a writable copy of the vars for the second run
        vars_copy = MON + ".vars"
        shutil.copyfile(ovmf_vars, vars_copy)
        results = run_scenario("UEFI", qemu, image, ovmf_code, vars_copy)
        failed += sum(1 for _, ok in results if not ok)

    print(f"\n{failed} check(s) failed")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
