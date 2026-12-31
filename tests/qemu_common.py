# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""Pieces shared by the QEMU-driven tests (boot_test, shell_drive, ...)."""

import contextlib
import os
import socket
import threading

# /etc/keyboard-setup (run by /etc/rc) blocks on this menu until it gets a
# number.  Every test that boots the userland session has to answer it.
KBD_PROMPT = "Select layout [1-5]:"
# US (2): the scripted keystrokes keep their QWERTY meaning.
KBD_ANSWER = b"2\r"


def kvm_usable():
    """True when QEMU can use /dev/kvm.

    PRISM_KVM=0 forces software emulation (TCG), PRISM_KVM=1 asks for KVM
    (still falling back to TCG, with a note, when /dev/kvm is not usable);
    unset means "KVM when available".
    """
    want = os.environ.get("PRISM_KVM", "").strip().lower()
    if want in ("0", "no", "false", "off"):
        return False
    ok = os.access("/dev/kvm", os.R_OK | os.W_OK)
    if not ok and want in ("1", "yes", "true", "on"):
        print("note: PRISM_KVM=1 but /dev/kvm is not usable, using TCG")
    return ok


def kvm_flags():
    """QEMU arguments that turn KVM on.  The default model, qemu64, keeps the CPU
    brand the tests pin; RDRAND seeds the random numbers at boot, which otherwise
    now and then takes a minute of interrupts, and Python waits for them."""
    return ["-enable-kvm", "-cpu", "qemu64,+rdrand"] if kvm_usable() else []


@contextlib.contextmanager
def kept_awake(cmd, path):
    """Run the machine of `cmd` in this context.  QEMU 11.2 now and then sleeps
    through the firmware's disk reads until something happens on its side: say
    something on its monitor (a socket at `path`), twice a second."""
    cmd += ["-monitor", "unix:%s,server,nowait" % path]
    done = threading.Event()

    def talk():
        s = None
        while not done.wait(0.5):
            try:
                if s is None:
                    c = socket.socket(socket.AF_UNIX)
                    c.connect(path)
                    s = c
                s.sendall(b"\n")
                s.recv(65536)
            except OSError:
                pass    # not listening yet, or over

    t = threading.Thread(target=talk, daemon=True)
    t.start()
    try:
        yield
    finally:
        done.set()
        t.join(2)
