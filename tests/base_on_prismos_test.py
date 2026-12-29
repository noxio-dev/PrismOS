#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
PrismOS builds its base system from source: the programs of usr/pkg, bash,
BusyBox, make, coreutils, diffutils, findutils, patch and pkg-config.  PrismOS
runs programs on one processor, so four machines share the work, each with a
disk that brings the sources and takes the result.

    tests/base_on_prismos_test.py build/prismos-dev.img [qemu]
    OVERLAY=build/selfbase/overlay tests/dev_test.py build/prismos-dev.img

build/selfbase keeps a log and the result of each part; overlay/ has the
programs where the image has them, for the other tests of the dev image.
PARTS="pkgs busybox" builds only those, and PARTS="terminal btop python binutils perl network"
the next programs, PARTS=gcc the compiler, then libgcc and libstdc++ with it;
PARTS="xbase xserver xlibs gtk desktop" the graphical ports, which hand each
other the sysroot of build/xorg-native: a part waits for those it needs, or
takes their last result, or else Linux's sysroot;
JOBS is the number of machines at a time (4), TEST_MEM the
memory of each (640M, more where a part says so).  COMPARE=1 only compares the last
result again.
"""
import os
import re
import shutil
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from rustc_test import boot, prepare                 # noqa: E402

REPO = os.path.dirname(HERE)
USERLAND = "sh usr/ports/userland/build.sh --jobs 1 --only '%s'"
T = "toolchain-src/"
# name: (commands, source archives in build/, recipes of usr/ports[, memory[, disk]])
PARTS = {
    "pkgs": (["python3 tools/prism.py build", "python3 tools/prism.py install --dest /mnt/PrismOS/build/pkg-root"],
             [], []),
    "shell": (["sh usr/ports/bash/build.sh --jobs 1", USERLAND % "make patch pkg-config"],
              [T + "bash-5.3.tar.gz", T + "make-4.4.1.tar.gz", T + "patch-2.8.tar.xz",
               T + "pkg-config-0.29.2.tar.gz"], ["bash", "userland", "nano"]),
    "coreutils": ([USERLAND % "coreutils"], [T + "coreutils-9.5.tar.xz"], ["userland"]),
    "busybox": (["sh usr/ports/busybox/build.sh --jobs 1", USERLAND % "diffutils findutils"],
                [T + "busybox-1.37.0.tar.bz2", T + "diffutils-3.10.tar.xz", T + "findutils-4.10.0.tar.xz"],
                ["busybox", "userland"]),
    "terminal": (["sh usr/ports/%s/build.sh --jobs 1" % p for p in ("ncurses", "nano", "htop")],
                 ["ncurses-src/ncurses-6.6.tar.gz", "nano-src/nano-9.3.tar.xz", "htop-src/htop-3.5.3.tar.xz"],
                 ["ncurses", "nano", "htop"]),
    "btop": (["sh usr/ports/btop/build.sh --jobs 1"], ["btop-src/v1.4.8.tar.gz"], ["btop"], "1536M"),
    "python": (["sh usr/ports/cpython/build.sh --jobs 1"], [T + "Python-3.14.10.tar.xz"], ["cpython"], "1024M"),
    "binutils": (["sh usr/ports/binutils/build.sh --jobs 1"], [T + "binutils-2.44.tar.xz"], ["binutils"], "768M"),
    "perl": (["sh usr/ports/perl/build.sh --jobs 1"], [T + "perl-5.44.0.tar.xz"], ["perl", "git"], "768M"),
    "devtools": (["sh usr/ports/devtools/build.sh --jobs 1"],
                 ["devtools-src/" + a for a in ("m4-1.4.20.tar.xz", "bison-3.8.2.tar.xz", "flex-2.6.4.tar.gz",
                                                "mako-1.4.3.tar.gz", "markupsafe-3.0.4.tar.gz", "pyyaml-6.0.3.tar.gz",
                                                "packaging-26.0.tar.gz", "lunasvg-3.5.0.tar.gz")],
                 ["devtools", "git"], "768M"),
    # one after the other: curl and OpenSSH need OpenSSL, git needs curl
    # (git refuses the checkout of OpenSSH, whose files belong to another user)
    "network": (["git config --global --add safe.directory '*'"] + ["sh usr/ports/%s/build.sh --jobs 1" % p for p in ("openssl", "curl", "openssh")]
                + ["sh usr/ports/git/build.sh --jobs 1"],
                [T + "openssl-3.5.10.tar.gz", T + "curl-8.24.0.tar.xz", T + "cacert-2026-12-03.pem",
                 "openssh-src/openssh-portable-V_10_6_P2", T + "git-2.98.0.tar.xz", T + "zlib-1.3.1.tar.gz"],
                ["openssl", "curl", "openssh", "git"], "768M"),
    "gcc": (["sh usr/ports/gcc-native/build.sh --jobs 1"],
            [T + a for a in ("gcc-14.2.0.tar.xz", "gmp-6.3.0.tar.xz", "mpfr-4.2.1.tar.xz", "mpc-1.3.1.tar.gz")],
            ["gcc-native", "binutils", "libstdcxx"], "2048M", "8192M"),
}


def ports(names):
    """The commands that build these ports, for sources `make` fetched."""
    return ["%ssh usr/ports/%s/build.sh%s" % (
        "env LIBDRM_LIBRARY=both " if p == "libdrm" else "", p,
        " --jobs 1" if p in TAKE_JOBS else "") for p in names.split()]


TAKE_JOBS = ("xorg xcore xfont xkbcvtfile xkbcomp libdrm pixman xinput xserver mesa glib gtk-deps "
             "gtk3 xfwm4 xfce xfce-apps").split()
# name: (ports, the parts whose sysroot it needs, other directories of build/, memory)
GRAPHICS = {
    "xbase": ("xorg xcore xfont xkbcvtfile xkbcomp xkbtools libdrm pixman xinput", (), (), "768M"),
    "xlibs": ("libxpm xeyes libxaw xbitmaps libxcursor libpng libjpeg imlib2 feh twm xterm xdpyinfo xauth xinit "
              "xclip xsetroot xclock xcalc", ("xbase",), ("ncurses-out",), "640M"),
    "xserver": ("mesa xserver xf86-input-evdev glxgears", ("xbase", "xlibs"), ("openssl-out",), "1024M"),
    "gtk": ("glib gtk-deps", ("xbase", "xlibs"), (), "1280M"),
    "desktop": ("gtk3 xfwm4 xfce xfce-apps", ("xbase", "xlibs", "xserver", "gtk"), (), "1536M"),
}
for name, (what, _, dirs, mem) in GRAPHICS.items():
    PARTS[name] = (ports(what), ["xorg-src"] + list(dirs), None, mem, "4096M")
SYSROOT = "xorg-native/sysroot"
# what they leave, laid out as the image has it
GRAPHICS_OUTS = (SYSROOT, *(p + "-out/root" for p in ("xserver", "xkbcomp", "gtk3", "xfce", "xfce-apps")),
                 *(p + "-out" for p in ("xkbtools", "xeyes", "feh", "twm", "xterm", "xdpyinfo", "xauth", "xinit",
                                        "xclip", "xsetroot", "xclock", "xcalc", "glxgears")))
BASE = ("pkgs", "shell", "coreutils", "busybox")
OUTS = ("pkg-out", "pkg-root", "bash-out", "busybox-out", "userland-out",
        "ncurses-out", "nano-out", "htop-out", "btop-out", "cpython-out", "binutils-out",
        "perl-out", "openssl-out", "curl-out", "openssh-out", "git-out", "devtools-out", "gcc-native-out", "gcc-runtime-out", *GRAPHICS_OUTS)
SCRIPT = """#!/bin/sh
export HOME=/root
mkdir -p /mnt; mount -t ext4 disk1 /mnt && cd /mnt/PrismOS || { echo "base: the end"; exit 1; }
(while sleep 60; do tail -n 1 /mnt/log | cut -c1-90; done) & p=$!
time sh /mnt/build.sh > /mnt/log 2>&1
r=$?
kill $p
[ $r = 0 ] && echo "build: ok" || tail -n 40 /mnt/log
grep -E 'MemFree|OomKills' /proc/meminfo
cd /; umount /mnt; sync
echo "base: the end"
"""


def sh(*argv, **kw):
    return subprocess.run(argv, check=True, **kw)


def make_disk(build, part, tmp):
    commands, archives, ports = PARTS[part][:3]
    tree = os.path.join(tmp, "tree")
    repo = os.path.join(tree, "PrismOS")
    shutil.copytree(os.path.join(REPO, "usr", "pkg"), os.path.join(repo, "usr", "pkg"), symlinks=True,
                    ignore=lambda d, names: ["build"] if os.path.exists(os.path.join(d, "prism.toml")) else [])
    for d in [""] if ports is None else ports + ["toolchain", "mlibc/linux-headers"]:
        shutil.copytree(os.path.join(REPO, "usr", "ports", d), os.path.join(repo, "usr", "ports", d))
    os.makedirs(os.path.join(repo, "tools"))
    for f in "prism.py", "native.env":
        shutil.copy2(os.path.join(REPO, "tools", f), os.path.join(repo, "tools"))
    for a in archives:
        os.makedirs(os.path.dirname(os.path.join(repo, "build", a)), exist_ok=True)
        a, to = os.path.join(build, a), os.path.join(repo, "build", a)
        if a.endswith("xorg-src"):  # the archives, and the config.sub that make xcore taught
            shutil.copytree(a, to, ignore=lambda d, names: [n for n in names if os.path.isdir(os.path.join(d, n))])
            if part != "xbase":
                os.mkdir(os.path.join(to, "libX11-1.8.10"))
                shutil.copy2(os.path.join(a, "libX11-1.8.10", "config.sub"), os.path.join(to, "libX11-1.8.10"))
        elif os.path.isdir(a):  # a git checkout, or what another port made
            shutil.copytree(a, to, symlinks=True)
        else:
            shutil.copy2(a, to)
    needs = GRAPHICS[part][1] if part in GRAPHICS else ()
    made = [os.path.join(build, "selfbase", n, SYSROOT) for n in needs]
    for sysroot in [d if os.path.isdir(d) else os.path.join(build, SYSROOT) for d in made]:
        os.makedirs(os.path.join(repo, "build", SYSROOT), exist_ok=True)
        sh("cp", "-a", sysroot + "/.", os.path.join(repo, "build", SYSROOT))
    with open(os.path.join(tree, "build.sh"), "w") as f:
        # /tmp holds 16 MiB: less than the assembly of one file of Python
        f.write("set -ex\nexport TMPDIR=/mnt/tmp\nmkdir -p $TMPDIR\nsh usr/ports/toolchain/native.sh\n"
                # as mk/config.mk does
                "set -a; . tools/native.env; set +a\nexport PATH=$PATH:$PWD/build/%s/usr/bin\n" % SYSROOT
                + "".join("time %s\n" % c for c in commands))
    disk = os.path.join(tmp, "disk.img")
    sh("mke2fs", "-q", "-t", "ext4", "-E", "root_owner=0:0", "-d", tree, disk,
       (PARTS[part][4:] or ("2048M",))[0])
    shutil.rmtree(tree)
    return disk


def build_part(argv, part, image):
    """One machine, its console on stdout."""
    build = os.path.dirname(os.path.abspath(argv[1]))
    out = os.path.join(build, "selfbase", part)
    shutil.rmtree(out, ignore_errors=True)
    os.makedirs(out)
    disk = make_disk(build, part, out)
    if "TEST_MEM" not in os.environ:
        os.environ["TEST_MEM"] = (PARTS[part][3:] or ("640M",))[0]
    text, missing = boot(argv, image, "base: the end", more=[
        # unsafe: the file system flushes once per operation, an fsync here each
        # time, and a disk that dies with this machine needs none
        "-drive", "id=out,file=%s,format=raw,if=none,snapshot=off,cache=unsafe" % disk,
        "-device", "ide-hd,drive=out,bus=ahci0.1",
        # to look into a machine that hangs: `gdbserver unix:PATH` there
        "-monitor", "unix:%s,server=on,wait=off" % os.path.relpath(os.path.join(out, "monitor"))])
    subprocess.run(["e2fsck", "-fn", disk], check=not missing)
    sh("debugfs", "-R", "dump /log %s" % os.path.join(out, "log"), disk, stderr=subprocess.DEVNULL)
    if missing or "build: ok" not in text:
        sys.exit("\nFAIL: %s (the disk is left in %s)" % (part, out))
    for d in OUTS:
        os.makedirs(os.path.dirname(os.path.join(out, d)), exist_ok=True)
        sh("debugfs", "-R", "rdump /PrismOS/build/%s %s" % (d, os.path.dirname(os.path.join(out, d))), disk,
           stderr=subprocess.DEVNULL)
    os.remove(disk)


def text_size(tools, path):
    out = subprocess.run([tools + "readelf", "-SW", path], capture_output=True, text=True).stdout
    found = re.findall(r" \.text\S* +PROGBITS +\w+ +\w+ +(\w+)", out)  # an archive has many
    return sum(int(x, 16) for x in found) if found else None


def place(out, rel):
    """Where the image has the file `rel` of build/`out`, None if it has it not."""
    if out == "pkg-root":
        return rel
    if out in GRAPHICS_OUTS:
        return rel if os.path.lexists(os.path.join(REPO, "build", "root", rel)) else None
    if out in ("nano-out", "ncurses-out") and rel.startswith("libncursesw.so"):
        return "usr/lib/" + rel
    if out == "gcc-runtime-out":  # the headers and libtool's files stay Linux's
        name = os.path.basename(rel)
        if name.startswith(("libstdc++.so.6.", "libgcc_s.so.")) and not name.endswith(".py"):
            return "usr/lib/" + ("libgcc_s.so.1" if "gcc_s" in name else "libstdc++.so.6")
        if name in ("libstdc++.a", "libsupc++.a"):
            return "usr/lib/" + name
        return rel if "/gcc/x86_64-prismos/" in rel and name.endswith((".a", ".o")) else None
    if out in ("gcc-native-out", "devtools-out") or out == "cpython-out" and rel.startswith("usr/"):
        return rel
    if out in ("curl-out", "git-out", "perl-out"):
        return rel[len("root/"):]
    if out == "openssh-out":
        return "usr/" + rel
    if out == "openssl-out":
        return None
    if out in ("pkg-out", "ncurses-out", "binutils-out") and "/" in rel or rel.endswith(".list"):
        return None
    return None if out == "pkg-out" else "usr/bin/" + os.path.basename(rel)


def on_linux(build, d, rel):
    """The file Linux makes for `rel` of build/`d`."""
    if d != "gcc-runtime-out":
        return os.path.join(build, d, rel)
    to = place(d, rel)
    if to and to.endswith((".so.1", ".so.6")):
        return os.path.join(build, "cxx-out", os.path.basename(to))
    if to and "/gcc/" in to:
        return os.path.join(build, "toolchain", to)
    return os.path.join(build, "toolchain/usr/x86_64-prismos/lib", os.path.basename(rel)) if to else None


def exports(tools, path):
    """The symbols a shared library gives."""
    out = subprocess.run([tools + "nm", "-D", "--defined-only", path], capture_output=True, text=True, check=True).stdout
    return {line.split()[-1] for line in out.splitlines()}


def compare(build, parts):
    """The same files as Linux makes, and overlay/."""
    base = os.path.join(build, "selfbase")
    tools = os.path.join(build, "toolchain", "usr", "bin", "x86_64-prismos-")
    over = os.path.join(base, "overlay")
    shutil.rmtree(over, ignore_errors=True)
    os.makedirs(over)
    bad = n = same = 0
    for part in parts:
        top = os.path.join(base, part)
        for d in OUTS:
            for path, _, files in os.walk(os.path.join(top, d)):
                for f in files:
                    here = os.path.join(path, f)
                    if os.path.islink(here):
                        continue
                    there = place(d, os.path.relpath(here, os.path.join(top, d)))
                    if there:
                        there = os.path.join(over, there)
                        os.makedirs(os.path.dirname(there), exist_ok=True)
                        shutil.copy2(here, there)
                    # Python's record of its own build has the paths, and more
                    # features here: configure can run its tests
                    if d == "pkg-root" or f.startswith("_sysconfigdata"):
                        continue
                    linux = on_linux(build, d, os.path.relpath(here, os.path.join(top, d)))
                    # GCC sees the C library's headers here: the whole limits.h
                    if linux is None or here.endswith("install-tools/include/limits.h"):
                        continue
                    if not os.path.exists(linux):
                        print("%-24s only on PrismOS" % f)
                        continue
                    a, b = text_size(tools, linux), text_size(tools, here)
                    if b is None and d in GRAPHICS_OUTS:
                        continue  # data, made by our GLib here and by the host's there
                    if b is None:  # a list, a script: the same text, but for the paths
                        with open(linux, "rb") as x, open(here, "rb") as y:
                            ok = (x.read().replace(REPO.encode(), b"/mnt/PrismOS") == y.read())
                    else:
                        # configure can run its tests here, and a program then
                        # takes more from the C library (nano: 3 %)
                        ok = a is not None and abs(a - b) <= a // 25
                        n += 1
                        same += a == b
                    if ".so." in f and (lost := exports(tools, linux) - exports(tools, here)):
                        print("%-24s does not export %s" % (f, " ".join(sorted(lost))))
                        ok = False
                    if a != b or not ok:
                        print("%-24s text %s bytes on Linux, %s on PrismOS%s" % (f, a, b, "" if ok else "  BAD"))
                    bad += not ok
        # and every file Linux makes
        for d in OUTS:
            if d in ("userland-out", "gcc-runtime-out") or d == SYSROOT and part != "desktop" or not os.path.isdir(os.path.join(top, d)) or d == "pkg-root":
                continue
            for path, _, files in os.walk(os.path.join(build, d)):
                for f in files:
                    rel = os.path.relpath(os.path.join(path, f), build)
                    if f != "nano-static" and not os.path.lexists(os.path.join(top, rel)):  # (no longer made)
                        print("%-24s missing on PrismOS" % rel)
                        bad += 1
    print("%d programs, %d with exactly Linux's code size, %d problems" % (n, same, bad))
    return bad


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    os.environ.setdefault("TEST_TIMEOUT", "5400")
    if os.environ.get("PART"):
        return build_part(sys.argv, os.environ["PART"], os.environ["IMAGE"])
    build = os.path.dirname(os.path.abspath(sys.argv[1]))
    base = os.path.join(build, "selfbase")
    os.makedirs(base, exist_ok=True)
    parts = os.environ.get("PARTS", "").split() or list(BASE)
    failed = []
    if not os.environ.get("COMPARE"):
        image = prepare(sys.argv, "ninja", SCRIPT, {})
        waiting, running = list(parts), {}
        while waiting or running:
            for part in list(waiting):
                needs = GRAPHICS[part][1] if part in GRAPHICS else ()
                if any(n in failed for n in needs):
                    waiting.remove(part)
                    failed.append(part)
                    print("%-10s not tried" % part, flush=True)
                if part not in waiting or any(n in waiting or n in running for n in needs) \
                        or len(running) >= int(os.environ.get("JOBS", "4")):
                    continue
                waiting.remove(part)
                with open(os.path.join(base, part + ".log"), "w") as log:
                    running[part] = (time.time(), subprocess.Popen(
                        [sys.executable, "-u", os.path.abspath(__file__), *sys.argv[1:]],
                        env={**os.environ, "PART": part, "IMAGE": image},
                        stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT))
                print("%-10s started" % part, flush=True)
            for part, (start, p) in list(running.items()):
                if p.poll() is not None:
                    del running[part]
                    failed += [part] * bool(p.returncode)
                    print("%-10s %s after %d s" % (part, "FAILED" if p.returncode else "ok",
                                                   time.time() - start), flush=True)
            time.sleep(1)
    bad = compare(build, [p for p in parts if p not in failed])
    if failed or bad:
        sys.exit("\nFAIL: the base system on PrismOS (%s; logs in %s)" % (" ".join(failed) or "differences", base))
    print("\nthe base system is built on PrismOS")


if __name__ == "__main__":
    main()
