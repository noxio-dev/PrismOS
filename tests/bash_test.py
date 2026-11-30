#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
The bash port's host-side proof (no QEMU needed): the cross-built
build/bash-out/bash runs under prism_emu, the repo's ptrace runner, and
answers the host's own bash text for text.

The runner implements the syscalls a single-process program makes -- no
fork, no exec, no pipes -- so the scripts below ride bash's own machinery
only: parameter expansion, arithmetic, arrays, [[ ]], brace expansion,
functions, case, printf, traps and the exit status.  That is enough to
catch the port's real hazards (the cross-compile answers, the bundled
readline / termcap link, the mlibc sysdeps bash's start-up reads) without
pretending to be the QEMU session tests/boot_test.py drives for the
fork / pipeline / job-control half.

    tests/bash_test.py [build/bash-out/bash] [--host-bash path]

The host bash is the oracle; --host-bash pins it (the image's bash is
5.3, but the features tested here are older than that).
"""

import os
import shutil
import subprocess
import sys
import tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

# Feature -> script.  No command substitution, no subshell, no external
# program: the emulator serves one process, and the runner's no-fork rule
# is the point of the split with QEMU.
SCRIPTS = [
    ("status", "false; echo st=$?; true; echo st=$?; exit 7"),
    ("parameters", "x=PrismOS; y=; echo ${x:-d} ${y:-d} ${#x} ${x/OS/os}"),
    ("arithmetic", "echo $((2**10)) $((7/2)) $((7%2)); "
                   "for ((i=0; i<3; i++)); do printf '%d ' $i; done; echo"),
    ("arrays", "a=(alpha beta gamma); echo ${a[1]} ${#a[@]} ${a[@]:1:2}"),
    ("test", "[[ abc == a* ]] && echo glob; [[ 7 -gt 3 ]] && echo gt; "
             "[[ -z '' ]] && echo empty"),
    ("brace", "echo {a,b}{1,2}"),
    ("functions", "f() { local x=$1; echo in:$x; }; f one; "
                  "g() { echo g:$#:$*; }; g a b c"),
    ("case", "for x in foo bar baz; do case $x in b*) echo B:$x;; *) echo O:$x;; esac; done"),
    ("printf", "printf '%s|%03d|%q\\n' 'a b' 7 'x y'"),
    ("trap", "trap 'echo leaving' EXIT; echo body"),
    ("extglob", "shopt -s extglob; [[ foobar == +(foo|bar) ]] && echo extglob"),
    ("nested", "x=5; if (( x > 3 )); then echo big; else echo small; fi; "
               "while (( x > 0 )); do x=$((x-1)); done; echo x=$x"),
]


def run(cmd, **kw):
    return subprocess.run(cmd, capture_output=True, timeout=60, **kw)


def main():
    args = sys.argv[1:]
    binary = os.path.join(ROOT, "build", "bash-out", "bash")
    host_bash = shutil.which("bash")
    i = 0
    while i < len(args):
        if args[i] == "--host-bash":
            host_bash = args[i + 1]
            i += 2
        else:
            binary = args[i]
            i += 1

    if not os.path.exists(binary):
        sys.exit(f"bash_test: no bash at {binary} (run `make bash` first)")
    if not host_bash:
        sys.exit("bash_test: no host bash to compare against")

    work = tempfile.mkdtemp(prefix="bash-test.")
    emu = os.path.join(work, "prism_emu")
    cc = subprocess.run(["cc", "-O2", "-w", "-o", emu,
                         os.path.join(ROOT, "prism_emu.c")],
                        capture_output=True)
    if cc.returncode:
        sys.exit("bash_test: cannot build prism_emu:\n" + cc.stderr.decode())

    checks = 0
    failures = 0

    def check(name, ok, detail=""):
        nonlocal checks, failures
        checks += 1
        if ok:
            print(f"  ok   {name}")
        else:
            failures += 1
            print(f"  FAIL {name}")
            if detail:
                print("\n".join("       " + line for line in detail.splitlines()))

    # The shell says who it is, with the triplet the port was configured for.
    got = run([emu, binary, binary, "--version"])
    text = got.stdout.decode(errors="replace")
    check("bash --version is 5.3 (x86_64-pc-prismos)",
          got.returncode == 0 and text.startswith("GNU bash, version 5.3")
          and "(x86_64-pc-prismos)" in text,
          text + got.stderr.decode(errors="replace"))

    # Every feature script: same stdout, same exit status as the host bash.
    # stderr is not compared: the guest's mlibc logs a few honest ENOSYS
    # warnings (sysconf(_SC_CHILD_MAX), the emulator's missing sigaction)
    # that the kernel serves and the runner does not.
    for name, script in SCRIPTS:
        guest = run([emu, binary, binary, "-c", script])
        host = run([host_bash, "--noprofile", "--norc", "-c", script])
        same = guest.stdout == host.stdout
        status = guest.returncode == host.returncode
        detail = (f"guest rc={guest.returncode} stdout={guest.stdout!r}\n"
                  f"host  rc={host.returncode} stdout={host.stdout!r}")
        check(f"{name}: text for text, same exit status", same and status, detail)

    # Syntax checking does not execute: bash -n parses the whole script.
    script = "if [[ -n x ]]; then echo yes; fi"
    guest = run([emu, binary, binary, "-n", "-c", script])
    check("bash -n parses without running", guest.returncode == 0 and not guest.stdout,
          guest.stderr.decode(errors="replace"))

    shutil.rmtree(work, ignore_errors=True)
    print(f"bash: {checks - failures}/{checks} checks passed")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
