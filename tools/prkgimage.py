#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
A PrismOS disk image from packages, on Linux: nothing is compiled.  prkg
downloads them, checks their signed list, and fills a directory; mkimage.py of
the package `loader` makes the disk.

    tools/prkgimage.py [-o build/prismos-prkgs.img] [package...]
    tools/prkgimage.py --installer build/install [package...]

Without a name, every package of the repository; `base` is what starts.  The
directory (--tree) is kept: the next time, only what is new is downloaded.
With --installer, no image: a directory for `prism-installer --source`.
Needs Python, mke2fs, mkfs.fat and mtools, like the images made from source.
"""
import argparse
import os
import shutil
import subprocess
import sys
import tempfile

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PRKG = [sys.executable, os.path.join(REPO, "tools", "prkg.py")]
CONF = os.path.join(REPO, "usr", "rootfs", "etc", "prkg.conf")
LINKS = {"bin": "usr/bin", "sbin": "usr/sbin", "lib": "usr/lib", "lib64": "usr/lib"}


def fill(root, packages=(), repo=None):
    """The packages, installed or brought up to date in the directory `root`.
    `repo`: a line of prkg.conf ("PLACE KEY") instead of the one of PrismOS."""
    for d in "etc", "usr/bin":
        os.makedirs(os.path.join(root, d), exist_ok=True)
    for link, to in LINKS.items():
        if not os.path.lexists(os.path.join(root, link)):
            os.symlink(to, os.path.join(root, link))
    conf = os.path.join(root, "etc/prkg.conf")
    if repo:
        with open(conf, "w") as f:
            f.write("repo %s\n" % repo)
    else:
        shutil.copyfile(CONF, conf)
    prkg = PRKG + ["--root", root]
    subprocess.run(prkg + ["update"], check=True)
    if not packages:
        found = subprocess.run(prkg + ["search"], check=True, capture_output=True, text=True).stdout
        packages = [line.split()[0] for line in found.splitlines()]
    subprocess.run(prkg + ["install", *packages], check=True)
    subprocess.run(prkg + ["upgrade"], check=True)
    shutil.copyfile(CONF, conf)                 # the system asks the server of PrismOS
    if os.path.exists(conf + ".prkg-dist"):
        os.unlink(conf + ".prkg-dist")


def image(root, out, free=2048):
    """The disk image of that directory, with `free` MiB left on it."""
    tools = os.path.join(root, "usr/lib/prismos")
    boot = os.path.join(tools, "boot")
    if not os.path.exists(os.path.join(tools, "mkimage.py")):
        sys.exit("prkgimage: no package `loader` in %s: add `base`" % root)
    size = sum(os.lstat(os.path.join(top, f)).st_size // 4096 + 1
               for top, _, names in os.walk(root) for f in names) * 4096
    with tempfile.TemporaryDirectory(dir=os.path.dirname(os.path.abspath(out))) as tmp:
        os.makedirs(os.path.join(tmp, "esp/EFI/BOOT"))
        shutil.copy(os.path.join(boot, "loader.efi"), os.path.join(tmp, "esp/EFI/BOOT/BOOTX64.EFI"))
        new = os.path.join(tmp, "image")
        subprocess.run([sys.executable, os.path.join(tools, "mkimage.py"), "--inc", os.path.join(tools, "prism.inc"),
                        "--boot0", boot + "/boot0.bin", "--boot1", boot + "/boot1.bin",
                        "--loader", boot + "/loader.bin", "--esp-dir", os.path.join(tmp, "esp"), "--root-dir", root,
                        "--root-size", str((size >> 20) * 9 // 8 + 64 + free), "-o", new],
                       check=True, stdout=subprocess.DEVNULL)
        os.replace(new, out)                    # whole, or the one before


def installer(root, out):
    """What prism-installer writes to a disk: the loaders, the ESP and the system."""
    boot = os.path.join(root, "usr/lib/prismos/boot")
    if not os.path.exists(os.path.join(boot, "loader.efi")):
        sys.exit("prkgimage: no package `loader` in %s: add `base`" % root)
    os.makedirs(os.path.join(out, "esp/EFI/BOOT"), exist_ok=True)
    for name in "boot0.bin", "boot1.bin", "loader.bin":
        shutil.copy(os.path.join(boot, name), out)
    shutil.copy(os.path.join(boot, "loader.efi"), os.path.join(out, "esp/EFI/BOOT/BOOTX64.EFI"))
    link = os.path.join(out, "root")
    if os.path.islink(link):
        os.unlink(link)
    os.symlink(os.path.relpath(root, out), link)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("packages", nargs="*", metavar="package")
    ap.add_argument("-o", dest="out", default=os.path.join(REPO, "build", "prismos-prkgs.img"))
    ap.add_argument("--tree", default=os.path.join(REPO, "build", "prkgs-root"))
    ap.add_argument("--repo", help='another repository: "DIRECTORY" or "https://... PUBLIC_KEY"')
    ap.add_argument("--installer", metavar="DIR", help="make the source directory of prism-installer")
    ap.add_argument("--free", type=int, default=2048, help="MiB left on the disk (%(default)s)")
    o = ap.parse_args()
    try:
        fill(o.tree, o.packages, o.repo)
        if o.installer:
            installer(o.tree, o.installer)
        else:
            image(o.tree, o.out, o.free)
    except subprocess.CalledProcessError as e:
        sys.exit(e.returncode)                  # it said why
    print("%s: %d packages" % (o.installer or o.out, len(os.listdir(os.path.join(o.tree, "var/lib/prkg/installed")))))


if __name__ == "__main__":
    main()
