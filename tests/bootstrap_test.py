#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
PrismOS builds PrismOS, and the result builds it again.

  first   the last results of the other tests (selflibctest, selfbasetest,
          selftoolstest, selfgcctest, selfgfxtest, selfrusttest, selfbuildtest)
          take the place of what Linux built in the dev image: no compiled file
          of it may come from Linux but Alpine's (/usr/linux)
  second  that system builds everything once more: the C library, every
          program with its own compilers, compared with Linux's, then the
          kernel, its modules, the loader and a disk image of all this, booted
          (BIOS, UEFI, live ISO)

Hours: PrismOS runs programs on one processor.  STAGES="libc parts image" are
those of the second round, to take it up again.  build/bootstrap keeps the trees
of both rounds, first/ and second/.

    tests/bootstrap_test.py build/prismos-dev.img [qemu [ovmf_code ovmf_vars]]
"""
import glob
import os
import re
import shutil
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from base_on_prismos_test import PARTS                # noqa: E402

BINARY = (b"\x7fELF", b"!<ar")


def assemble(build, to):
    """What PrismOS built, where the image has it."""
    shutil.rmtree(to, ignore_errors=True)
    for part in "selfbase", "selflibc":
        shutil.copytree(os.path.join(build, part, "overlay"), to, symlinks=True, dirs_exist_ok=True)
    os.makedirs(os.path.join(to, "boot", "kernel"))
    shutil.copy2(os.path.join(build, "selfbuild", "kernel"), os.path.join(to, "boot", "kernel"))
    version, = os.listdir(os.path.join(build, "root-dev", "usr", "lib", "modules"))
    modules = os.path.join(to, "usr", "lib", "modules", version)
    os.makedirs(modules)
    for f in glob.glob(os.path.join(build, "selfbuild", "*.kmod")):
        shutil.copy2(f, modules)


def from_linux(build, tree):
    """The compiled files of the dev image that `tree` does not replace."""
    root = os.path.join(build, "root-dev")
    left, n = [], 0
    for path, dirs, files in os.walk(root):
        if path == os.path.join(root, "usr"):
            dirs.remove("linux") if "linux" in dirs else None
        for f in files:
            here = os.path.join(path, f)
            if os.path.islink(here) or not os.path.isfile(here):
                continue
            with open(here, "rb") as h:
                if h.read(4) not in BINARY:
                    continue
            n += 1
            rel = os.path.relpath(here, root)
            # std's names have a hash of the flags too
            if not glob.glob(re.sub(r"-[0-9a-f]{16}\.r", "-*.r", os.path.join(glob.escape(tree), glob.escape(rel)))):
                left.append(rel)
    return n, left


def unresolved(build, *trees):
    """{file: the symbols that none of the libraries it names gives}, for the
    dev image with `trees` laid over it."""
    root = os.path.join(build, "root-dev")
    readelf = os.path.join(build, "toolchain", "usr", "bin", "x86_64-prismos-readelf")
    files = {}
    for tree in (root, *trees):
        for path, dirs, names in os.walk(tree):
            if path == os.path.join(root, "usr") and "linux" in dirs:
                dirs.remove("linux")
            for f in names:
                here = os.path.join(path, f)
                rel = os.path.relpath(here, tree)
                if os.path.isfile(here) and not (tree != root and os.path.islink(os.path.join(root, rel))):
                    with open(here, "rb") as h:
                        if h.read(4) == b"\x7fELF":
                            files[rel] = os.path.realpath(here) if tree == root else here
    for rel in list(files):  # a link of the image to a file that a tree replaces
        real = os.path.relpath(files[rel], root)
        files[rel] = files.get(real, files[rel])
    info = {}
    for path in set(files.values()):
        text = subprocess.run([readelf, "-dW", "--dyn-syms", path], capture_output=True, text=True).stdout
        needed = re.findall(r"\(NEEDED\).*\[(.+)\]", text)
        gives, wants = set(), set()
        for line in text.splitlines():
            m = re.match(r" *\d+: \w+ +\w+ +\w+ +(\w+) +\w+ +(\w+) +([^@\s]+)", line)
            if m and m[2] != "UND":
                gives.add(m[3])
            elif m and m[1] == "GLOBAL":
                wants.add(m[3])
        info[path] = needed, gives, wants
    libs = {os.path.basename(rel): path for rel, path in files.items() if rel.startswith("usr/lib/") and rel.count("/") == 2}
    bad = {}
    for rel, path in files.items():
        seen, todo, found = set(), [path], set()
        while todo:
            here = todo.pop()
            if here not in seen:
                seen.add(here)
                found |= info[here][1]
                todo += [libs[n] for n in info[here][0] if n in libs]
        if info[path][0] and info[path][2] - found:
            bad[rel] = info[path][2] - found
    return bad


def check(build, name):
    tree = os.path.join(build, "bootstrap", name)
    assemble(build, tree)
    # (a module takes some from the program that loads it: only what is new counts)
    before, after = unresolved(build), unresolved(build, tree)
    lost = {rel: syms - before.get(rel, set()) for rel, syms in after.items()}
    lost = {rel: syms for rel, syms in lost.items() if syms}
    for rel, syms in sorted(lost.items()):
        print("%s: %s has no library for %s" % (name, rel, " ".join(sorted(syms)[:5])))
    if lost:
        sys.exit("\nFAIL: programs that would not run")
    n, left = from_linux(build, tree)
    print("%s: %d compiled files in the image, %d from Linux %s" % (name, n, len(left), " ".join(left)), flush=True)
    if left:
        sys.exit("\nFAIL: PrismOS did not build all of the image")
    return tree


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    build = os.path.dirname(os.path.abspath(sys.argv[1]))
    stages = os.environ.get("STAGES", "libc parts image").split()
    first = os.path.join(build, "bootstrap", "first")
    if "libc" in stages or not os.path.isdir(first):
        first = check(build, "first")

    def test(name, tree, **env):
        print("\n==== %s" % name, flush=True)
        if subprocess.run([sys.executable, "-u", os.path.join(HERE, name), *sys.argv[1:]],
                          env={**os.environ, "OVERLAY": tree, **env}).returncode:
            sys.exit("\nFAIL: %s on the PrismOS that PrismOS built" % name)

    if "libc" in stages:
        test("libc_on_prismos_test.py", first)
        # the programs of the second round are linked with the C library it starts with
        shutil.copytree(os.path.join(build, "selflibc", "overlay"), first, symlinks=True, dirs_exist_ok=True)
    if "parts" in stages:
        test("base_on_prismos_test.py", first, PARTS=os.environ.get("PARTS") or " ".join(PARTS), TEST_TIMEOUT="28800")
    if "image" in stages:
        os.environ["TEST_TIMEOUT"] = "3000"
        test("image_on_prismos_test.py", check(build, "second"), SOURCE="1")
        check(build, "second")  # with the kernel just made
    print("\nPrismOS, built by PrismOS, has built PrismOS")


if __name__ == "__main__":
    main()
