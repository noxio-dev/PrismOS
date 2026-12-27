#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
The source tree of the cargo that runs on PrismOS: a copy of cargo, whole,
network and git included, with the crates that list the systems they know
taught PrismOS and a small rustix.

    patch_cargo.py <rustc source> <libc crate> <port> <output>
"""
import os
import re
import sys

from port_tree import put, tree, vendored

SRC, LIBC, PORT, OUT = (os.path.abspath(a) for a in sys.argv[1:5])
CARGO = os.path.join(SRC, "src/tools/cargo")
VENDOR = os.path.join(SRC, "vendor")

# mlibc, like the Hurd's libc, has the common part of the Linux API
HURD = 'target_os = "hurd",'
PRISMOS = HURD + ' target_os = "prismos",'


def no_mreqn(indent):
    """The multicast calls that take an ip_mreqn, which mlibc has not."""
    lines = [indent + 'target_os = "%s",\n' % o for o in ("aix", "haiku", "illumos", "netbsd")]
    return "".join(lines), "".join(lines) + indent + 'target_os = "prismos",\n'


CRATES = {
    "getrandom-0.4.3": {
        "src/backends.rs": [(HURD, PRISMOS)],
        "src/utils/get_errno.rs": [(HURD, PRISMOS)],
        "Cargo.toml": [(HURD, PRISMOS)]},
    "socket2-0.6.4": {
        "src/socket.rs": [(HURD, PRISMOS, 11), (*no_mreqn(" " * 8), 2)],
        "src/sys/unix.rs": [(HURD, PRISMOS, 8), (*no_mreqn(" " * 4), 1)]},
}
patches = {"libc": LIBC, "rustix": os.path.join(PORT, "crates", "rustix")}
for crate, changes in CRATES.items():
    path = os.path.join(OUT, "vendor-prismos", crate)
    tree(os.path.join(VENDOR, crate), path, changes)
    patches[crate.rsplit("-", 1)[0]] = path

with open(os.path.join(CARGO, "Cargo.toml")) as f:
    manifest = f.read()
for bench in ("benchsuite", "capture"):
    line = '  "benches/%s",\n' % bench
    if line not in manifest:
        sys.exit("ports/rustc: no %r in cargo's Cargo.toml" % line)
    manifest = manifest.replace(line, "")
tree(CARGO, OUT, {}, skip=("tests", "benches", "target", ".cargo"), but=("Cargo.toml", "Cargo.lock"))
put(os.path.join(OUT, "Cargo.toml"), manifest + "\n[patch.crates-io]\n" +
    "".join('%s = { path = "%s" }\n' % p for p in sorted(patches.items())))
vendored(OUT, VENDOR)
# The lock file, with the ported libc's version; cargo adds the other patches.
lock = os.path.join(OUT, "Cargo.lock")
if not os.path.exists(lock):
    with open(os.path.join(CARGO, "Cargo.lock")) as f:
        text = f.read()
    version = os.path.basename(LIBC).rsplit("-", 1)[1]
    text, n = re.subn(r'(name = "libc"\nversion = )"[^"]*"\nsource = .*\nchecksum = .*\n',
                      r'\g<1>"%s"\n' % version, text)
    if n != 1:
        sys.exit("ports/rustc: no libc in cargo's Cargo.lock")
    put(lock, text)
