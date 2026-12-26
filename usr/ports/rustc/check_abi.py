#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# check_abi.py -- compare the libc crate's PrismOS module with mlibc.
#
# Rust reads no C header: overlay/libc_prismos_mod.rs repeats mlibc's types and
# constants by hand, and a wrong one is silent (a lock too small for the C
# library overwrites whatever follows it).  This asks both compilers:
#
#   1. x86_64-prismos-gcc gives each constant's value, each structure's size
#      and each field's offset, from the sysroot's headers;
#   2. the PrismOS rustc type-checks the libc crate, then a list of assertions
#      with those numbers;
#   3. every function the module declares must exist in the sysroot's libc.a.
#
# Nothing is linked or optimised: a few seconds on one core.
#
#   python3 usr/ports/rustc/check_abi.py [--libc <libc crate>] [--rustc <rustc>]
import argparse
import glob
import os
import re
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.abspath(os.path.join(HERE, "..", "..", ".."))
TARGET = "x86_64-unknown-prismos"

HEADERS = """sys/types dirent dlfcn elf errno fcntl fnmatch glob grp ifaddrs langinfo
limits link locale malloc math net/if netdb netinet/in netinet/tcp poll pthread pty pwd
sched semaphore signal spawn stdio stdlib string sys/auxv sys/epoll sys/eventfd sys/file
sys/inotify sys/ioctl sys/mman sys/mount sys/prctl sys/random sys/resource sys/select
sys/sendfile sys/shm sys/signalfd sys/socket sys/stat sys/statfs sys/statvfs sys/syscall
sys/time sys/timerfd sys/times sys/uio sys/un sys/utsname sys/wait termios time unistd
utime utmp wchar""".split()

# Rust's name for a field, where C spells it differently.
FIELDS = {
    ("sigaction", "sa_sigaction"): "__sa_handler",
    ("epoll_event", "u64"): "data",
    ("termios", "c_ispeed"): "c_ibaud",
    ("termios", "c_ospeed"): "c_obaud",
    ("stat", "st_atime"): "st_atim.tv_sec",
    ("stat", "st_atime_nsec"): "st_atim.tv_nsec",
    ("stat", "st_mtime"): "st_mtim.tv_sec",
    ("stat", "st_mtime_nsec"): "st_mtim.tv_nsec",
    ("stat", "st_ctime"): "st_ctim.tv_sec",
    ("stat", "st_ctime_nsec"): "st_ctim.tv_nsec",
}
# Not a C constant of that name.
SKIP_CONSTS = {"UTSLENGTH"}
# Shared structures (src/unix/mod.rs) worth checking as well.
SHARED = """group utimbuf timeval timespec rlimit rusage ipv6_mreq hostent iovec pollfd
winsize linger sigval itimerval tms servent protoent in6_addr""".split()


def fail(msg):
    sys.exit("check_abi: " + msg)


def run(cmd, what):
    r = subprocess.run(cmd, capture_output=True, text=True,
                       env=dict(os.environ, RUSTC_BOOTSTRAP="1"))
    if r.returncode:
        fail("%s failed:\n%s" % (what, r.stderr[:6000]))
    return r.stdout


def structs(text):
    """name -> public fields, for each `pub struct name { ... }`."""
    out = {}
    for m in re.finditer(r"^    pub struct (\w+) \{\n(.*?)^    \}", text, re.M | re.S):
        out[m[1]] = re.findall(r"^        pub (\w+):", m[2], re.M)
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--libc", default=os.path.join(REPO, "build/rustc-src/libc-0.2.189"))
    ap.add_argument("--rustc", default=os.path.join(REPO, "build/rustc-out/bin/rustc"))
    ap.add_argument("--prefix", default=os.path.join(REPO, "build/toolchain/usr"))
    a = ap.parse_args()
    gcc = os.path.join(a.prefix, "bin/x86_64-prismos-gcc")
    sysroot = os.path.join(a.prefix, "x86_64-prismos/usr")
    module = open(os.path.join(HERE, "overlay/libc_prismos_mod.rs")).read()
    shared = open(os.path.join(a.libc, "src/unix/mod.rs")).read()

    consts = [n for n, ty in re.findall(r"^pub const (\w+): ([^=]+?) =", module, re.M)
              if n not in SKIP_CONSTS and not n.endswith("_INITIALIZER")]
    if len(consts) != len(set(consts)):
        fail("constants declared twice: %s" % sorted({n for n in consts if consts.count(n) > 1}))
    types = structs(module)
    all_shared = structs(shared)
    types.update({n: all_shared[n] for n in SHARED})
    scalars = re.findall(r"^pub type (\w+) = ", module, re.M)
    scalars = [t for t in scalars if t != "cpu_mask"]

    with tempfile.TemporaryDirectory() as tmp:
        c = ["#define _GNU_SOURCE 1", "#include <stddef.h>"]
        c += ["#include <%s.h>" % h for h in HEADERS
              if os.path.exists(os.path.join(sysroot, "include", h + ".h"))]
        c.append("void probe(void) {")

        def ask(key, expr):
            c.append('__asm__("@@ %s %%0" :: "i"((long long)(%s)));' % (key, expr))

        text = "\n".join(c)
        pre = run([gcc, "-E", "-P", "-x", "c", write(tmp, "h.c", text.replace("void probe(void) {", ""))],
                  "the preprocessor")
        for n in consts:
            ask("C:" + n, n)
        for t in scalars:
            ask("S:" + t, "sizeof(%s)" % t)
        for t, fields in types.items():
            tag = re.search(r"\b(struct|union)\s+(?:__attribute__\s*\(\(.*?\)\)\s*)?%s\s*\{" % t, pre)
            typedef = re.search(r"\}\s*(?:__attribute__\s*\(\(.*?\)\)\s*)?%s\s*;" % t, pre)
            if not tag and not typedef:
                typedef = re.search(r"\btypedef\b[^;{}]*\b%s\s*;" % t, pre)
            if not tag and not typedef:
                fail("mlibc has no type called %s" % t)
            ct = "%s %s" % (tag[1], t) if tag else t
            ask("S:" + t, "sizeof(%s)" % ct)
            ask("A:" + t, "_Alignof(%s)" % ct)
            for f in fields:
                ask("O:%s.%s" % (t, f), "offsetof(%s, %s)" % (ct, FIELDS.get((t, f), f)))
        c.append("}")
        run([gcc, "-w", "-S", "-o", tmp + "/p.s", write(tmp, "p.c", "\n".join(c))], "the C probe")
        got = re.findall(r"@@ (\S+) \$(-?\d+)", open(tmp + "/p.s").read())

        rs = ["#![no_std]", "#![allow(deprecated, overflowing_literals)]", "extern crate libc;",
              "use core::mem::{align_of, offset_of, size_of};"]
        for key, v in got:
            kind, name = key.split(":", 1)
            if kind == "C":
                # Same low 32 bits: C spells some flags as unsigned.
                if name.startswith("RTLD_") or name == "MAP_FAILED":
                    if name in ("RTLD_DEFAULT", "RTLD_NEXT", "MAP_FAILED"):
                        continue  # pointers: not comparable in a constant
                e = "libc::%s as i64 as u32 == %s_i64 as u32" % (name, v)
            elif kind == "S":
                e = "size_of::<libc::%s>() == %s" % (name, v)
            elif kind == "A":
                e = "align_of::<libc::%s>() == %s" % (name, v)
            else:
                t, f = name.split(".")
                e = "offset_of!(libc::%s, %s) == %s" % (t, f, v)
            rs.append('const _: () = assert!(%s, "%s: C says %s");' % (e, name, v))

        base = [a.rustc, "--target", TARGET, "--edition", "2021", "--crate-type", "rlib",
                "--emit", "metadata", "--out-dir", tmp]
        run(base + ["--crate-name", "libc", "--cap-lints", "allow",
                    os.path.join(a.libc, "src/lib.rs")], "type-checking the libc crate")
        # As std builds it: another crate name for core, and no prelude.
        libdir = os.path.join(os.path.dirname(a.rustc), "../lib/rustlib", TARGET, "lib")
        core = glob.glob(os.path.join(libdir, "librustc_std_workspace_core-*.rmeta"))
        if core:
            os.mkdir(tmp + "/std")
            run(base[:-1] + [tmp + "/std", "--crate-name", "libc", "--cap-lints", "allow",
                             "-Zforce-unstable-if-unmarked", "--cfg", 'feature="rustc-dep-of-std"',
                             "--extern", "rustc_std_workspace_core=" + core[0],
                             os.path.join(a.libc, "src/lib.rs")], "type-checking libc for std")
        r = subprocess.run(base + ["--crate-name", "abi", "--extern", "libc=" + tmp + "/liblibc.rmeta",
                                   write(tmp, "abi.rs", "\n".join(rs))], capture_output=True, text=True)
        if r.returncode:
            bad = sorted(set(re.findall(r"evaluation panicked: (.*)", r.stderr)))
            fail("%d differences with mlibc:\n  %s" % (len(bad), "\n  ".join(bad)) if bad
                 else r.stderr[:6000])

    fns = re.findall(r"^    pub fn (\w+)\(", module[module.index('extern "C" {'):], re.M)
    nm = run([os.path.join(a.prefix, "bin/x86_64-prismos-nm"), "--defined-only",
              os.path.join(sysroot, "lib/libc.a")], "nm")
    have = {l.split()[2] for l in nm.splitlines() if len(l.split()) == 3}
    missing = sorted(set(fns) - have)
    if missing:
        fail("declared but not in libc.a: " + " ".join(missing))
    print("check_abi: %d values agree with mlibc, %d functions found in libc.a"
          % (len(rs) - 4, len(set(fns))))


def write(tmp, name, text):
    path = os.path.join(tmp, name)
    with open(path, "w") as f:
        f.write(text + "\n")
    return path


main()
