#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
Host test for phase 5.1 (native binutils): the cross-built `as` and `ld` of
build/binutils-out are PrismOS static PIEs; prism_emu.c executes them here,
the same way tests/binutils_test.py runs the other five.  The proof the
phase asks for -- "run on PrismOS to assemble and link a program" -- is made
end to end with no host tool in the loop but the judge:

  1. `as` (under the emulator) turns ports/binutils/selfhost/hello.s into an
     object; its disassembly + relocations must read the same as the object
     the host's own `as` makes from the same source
  2. `ld` (under the emulator) links that object into a static PIE; the
     program headers must match the host linker's for the same command
  3. the linked program runs under the emulator and prints its message
  4. the archive path: `ar rc` the object, link out of the archive (-L / -l),
     same result -- what a `make` driven build does
  5. a bad input fails cleanly (non-zero status, a message, no output file)

The libc-linked half (hello-libc.o against /usr/lib/libc.a) needs the real
sysroot layout of the dev image: it is tests/dev_test.py's, under QEMU.

    tests/selfhost_test.py [-k]

Needs: a C compiler for the emulator, the host's binutils, the staged tools
(`make binutils`).  -k keeps the temp dir.
"""
import os
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(HERE)
EMU_SRC = os.path.join(REPO, "prism_emu.c")
EMU_BIN = os.path.join(REPO, "build", "selfhost-test", "prism_emu")
OUT = os.path.join(REPO, "build", "binutils-out")
SRC = os.path.join(REPO, "ports", "binutils", "selfhost", "hello.s")
MSG = "assembled and linked on PrismOS\n"
LDFLAGS = ["-pie", "--no-dynamic-linker", "-z", "separate-code",
           "-z", "max-page-size=4096", "-z", "noexecstack", "-z", "norelro",
           "-e", "_start", "--hash-style=sysv"]

keep = "-k" in sys.argv
failures, passes = [], 0


def run(cmd, **kw):
    kw.setdefault("timeout", 300)
    env = dict(os.environ, PRISM_EMU_ALARM="120")
    p = subprocess.run(cmd, capture_output=True, text=True, env=env, **kw)
    return p.returncode, p.stdout, p.stderr


def check(name, ok, detail=""):
    global passes
    if ok:
        passes += 1
        print("  ok   %s" % name)
    else:
        failures.append(name)
        print("  FAIL %s%s" % (name, (" -- " + detail[:400]) if detail else ""))


def emu(tool, args, cwd):
    """A staged tool under the emulator: argv[0] is the tool name, the rest
    follow (prism_emu hands argv[2:] to the guest verbatim)."""
    return run([EMU_BIN, os.path.join(OUT, tool), tool] + list(args), cwd=cwd)


def host(cmd, cwd):
    return run(cmd, cwd=cwd)


def main():
    for t in ("as", "ld", "ar"):
        if not os.path.isfile(os.path.join(OUT, t)):
            sys.exit("selfhost_test: build/binutils-out/%s missing -- run `make binutils`" % t)
    os.makedirs(os.path.dirname(EMU_BIN), exist_ok=True)
    print("== prism_emu ==")
    rc, _, err = run(["gcc", "-O2", "-o", EMU_BIN, EMU_SRC])
    if rc:
        sys.exit("selfhost_test: emulator does not build:\n" + err)

    tmp = tempfile.mkdtemp(prefix="selfhost.")
    try:
        shutil.copy(SRC, os.path.join(tmp, "hello.s"))
        print("== as, under the emulator ==")
        rc, _, err = emu("as", ["-o", "hello.o", "hello.s"], tmp)
        check("as assembles hello.s", rc == 0 and os.path.isfile(os.path.join(tmp, "hello.o")), err)
        host("as -o host.o hello.s".split(), tmp)
        dis = lambda f: host(["objdump", "-dr", f], tmp)[1].split("\n", 2)[2:]
        check("object disassembles like the host's", dis("hello.o") == dis("host.o") != [])

        print("== ld, under the emulator ==")
        rc, _, err = emu("ld", LDFLAGS + ["-o", "hello", "hello.o"], tmp)
        check("ld links hello.o", rc == 0 and os.path.isfile(os.path.join(tmp, "hello")), err)
        host(["ld"] + LDFLAGS + ["-o", "host", "host.o"], tmp)
        ph = lambda f: host(["readelf", "-lW", f], tmp)[1].split("\n", 1)[1:]
        check("program headers match the host linker's", ph("hello") == ph("host") != [])

        print("== the program ==")
        rc, out, err = run([EMU_BIN, os.path.join(tmp, "hello"), "hello"], cwd=tmp)
        check("hello runs and prints its message", rc == 0 and MSG in out, out + err)

        print("== ar + ld -L -l ==")
        rc, _, err = emu("ar", ["rc", "libhello.a", "hello.o"], tmp)
        check("ar packs the object", rc == 0, err)
        rc, _, err = emu("ld", LDFLAGS + ["-o", "hello2", "-L.", "-lhello"], tmp)
        # an archive member is pulled by an undefined symbol only: -e _start
        # is one, so the member comes in
        rc2, out, err2 = run([EMU_BIN, os.path.join(tmp, "hello2"), "hello2"], cwd=tmp) \
            if rc == 0 else (1, "", err)
        check("link out of the archive runs the same", rc == 0 and MSG in out, err + err2)

        print("== a bad input ==")
        open(os.path.join(tmp, "bad.s"), "w").write("\tmovl $1, %nonsense\n")
        rc, _, err = emu("as", ["-o", "bad.o", "bad.s"], tmp)
        check("as refuses bad assembly", rc != 0 and "Error" in err, err)
        rc, _, err = emu("ld", LDFLAGS + ["-o", "nope", "missing.o"], tmp)
        check("ld refuses a missing object", rc != 0 and not os.path.exists(os.path.join(tmp, "nope")), err)
    finally:
        if keep:
            print("kept", tmp)
        else:
            shutil.rmtree(tmp, ignore_errors=True)

    print("\nselfhost: %d passed, %d failed" % (passes, len(failures)))
    if failures:
        sys.exit(1)


if __name__ == "__main__":
    main()
