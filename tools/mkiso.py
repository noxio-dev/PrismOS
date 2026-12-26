#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
mkiso.py - build the PrismOS live ISO.

The ISO carries ONE shared boot image, boot.img: a FAT32 volume holding the
UEFI loader, the boot tree (/boot/kernel/kernel, /boot/lua/*, the loader
configuration) and the live root filesystem (/boot/rootfs.img, an ext4 image
mounted from RAM by the kernel).  The boot chain is appended after the FAT
volume so it never touches the filesystem:

  * UEFI: El Torito EFI entry -> the FAT32 volume, BOOTX64.EFI starts, the
    loader reads the boot tree and rootfs.img from it.
  * BIOS: El Torito hard-disk-emulation entry -> the same image.  Its FAT32
    VBR's jump lands on boot0vbr code (patched with the tail LBA), boot1 and
    the BIOS loader come from the appended tail, and the loader then sees the
    FAT32 volume at LBA 0.

The kernel mounts the rootfs module as "/" (ext4 in RAM), so no CD/ATAPI
driver is needed and the image stays writable during the session.
"""

import argparse
import os
import shutil
import struct
import subprocess
import sys
import tempfile

SECTOR = 512
# the geometry in partition entry 0 of sys/boot/boot0/boot0vbr.S
CHS_SECTORS = 1024 * 255 * 63
BOOT1_SECTORS = 16
BOOT1_MAGIC = 0x31425250  # "PRB1"
VBR_CODE_OFF = 0x5A       # FAT32 BPB ends here
VBR_DAP_LBA_OFF = 0x176 + 8  # boot0vbr: code starts at 0x5A, DAP at +0x176
VBR_MAX = 0x1FE - VBR_CODE_OFF

ROOTFS_MODULE_CONF = """
# Live ISO: the kernel mounts this ext4 image from RAM as /.
rootfs_load="YES"
rootfs_name="/boot/rootfs.img"
rootfs_type="rootfs"
"""


def run(cmd, **kw):
    subprocess.run(cmd, check=True, **kw)


def dir_size(path):
    total = 0
    for root, dirs, files in os.walk(path):
        for name in dirs + files:
            p = os.path.join(root, name)
            try:
                total += os.lstat(p).st_size
            except OSError:
                pass
    return total


def chown_root(root_dir, img, workdir):
    """mke2fs -d copies the build host's uid/gid onto every file; rewrite them
    to 0 with debugfs, without root or fakeroot on the host."""
    cmds = []
    for dirpath, dirnames, filenames in os.walk(root_dir):
        rel = os.path.relpath(dirpath, root_dir)
        for name in dirnames + filenames:
            path = "/" + (name if rel == "." else os.path.join(rel, name))
            path = path.replace("\\", "\\\\").replace('"', '\\"')
            cmds.append('sif "%s" uid 0' % path)
            cmds.append('sif "%s" gid 0' % path)
    script = os.path.join(workdir, "chown.debugfs")
    with open(script, "w") as f:
        f.write("\n".join(cmds) + "\n")
    subprocess.run(["debugfs", "-w", "-f", script, img], check=True,
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def build_rootfs(work, root_dir, size_mib):
    img = os.path.join(work, "rootfs.img")
    if size_mib is None:
        used = dir_size(root_dir)
        size_mib = max(64, (used * 112 // 100 + 32 * 1024 * 1024) // (1024 * 1024))
    with open(img, "wb") as f:
        f.truncate(size_mib * 1024 * 1024)
    try:
        run(["mke2fs", "-q", "-F", "-t", "ext4", "-L", "PRISMROOT", "-m", "0",
             "-E", "root_owner=0:0", "-d", root_dir, img])
    except subprocess.CalledProcessError:
        sys.exit("mkiso: mke2fs failed: the root tree does not fit in %d MiB "
                 "(raise ISO_ROOTFS_SIZE)" % size_mib)
    chown_root(root_dir, img, work)
    return img, size_mib


def mcopy(img, src, dst, env, recursive=False):
    cmd = ["mcopy", "-i", img, "-o"]
    if recursive:
        cmd.append("-s")
    cmd += ["-m", src, dst]
    run(cmd, env=env)


def build_boot_fat(work, args, rootfs_img, rootfs_mib):
    """FAT32 image with the boot tree and rootfs.img, then the BIOS tail and
    the VBR patch.  It is at once the UEFI ESP El Torito image and the BIOS
    hard-disk-emulation image."""
    boot_tree = (os.path.getsize(args.kernel) + os.path.getsize(args.loader_efi)
                 + dir_size(args.lua_dir) + dir_size(os.path.dirname(args.defaults))
                 + 4 * 1024 * 1024)
    # FAT32 needs at least 65525 clusters (34 MiB at 512 B clusters) and some
    # breathing room for the directory/FAT overhead: +8 MiB.
    esp_mib = max(36, rootfs_mib + (boot_tree + 1024 * 1024 - 1) // (1024 * 1024) + 8)
    img = os.path.join(work, "boot.img")
    with open(img, "wb") as f:
        f.truncate(esp_mib * 1024 * 1024)
    run(["mkfs.fat", "-F", "32", "-n", "PRISMISO", img],
        stdout=subprocess.DEVNULL)

    env = dict(os.environ, MTOOLS_SKIP_CHECK="1", TZ="UTC")
    for d in ("EFI", "EFI/BOOT", "boot", "boot/lua", "boot/defaults", "boot/kernel"):
        run(["mmd", "-i", img, "::/" + d], env=env)
    mcopy(img, args.loader_efi, "::/EFI/BOOT/BOOTX64.EFI", env)
    for name in sorted(os.listdir(args.lua_dir)):
        if name.endswith(".lua"):
            mcopy(img, os.path.join(args.lua_dir, name), "::/boot/lua/" + name, env)
    mcopy(img, args.defaults, "::/boot/defaults/loader.conf", env)
    with open(args.loader_conf, "rb") as f:
        conf = f.read()
    if not conf.endswith(b"\n"):
        conf += b"\n"
    conf_path = os.path.join(work, "loader.conf")
    with open(conf_path, "wb") as f:
        f.write(conf + ROOTFS_MODULE_CONF.encode())
    mcopy(img, conf_path, "::/boot/loader.conf", env)
    mcopy(img, args.kernel, "::/boot/kernel/kernel", env)
    mcopy(img, rootfs_img, "::/boot/rootfs.img", env)

    # ---- BIOS boot tail: boot1 + loader right after the FAT volume --------
    boot1 = bytearray(open(args.boot1, "rb").read())
    if len(boot1) != BOOT1_SECTORS * SECTOR:
        sys.exit("mkiso: boot1.bin must be %d bytes" % (BOOT1_SECTORS * SECTOR))
    if struct.unpack_from("<I", boot1, 0)[0] != BOOT1_MAGIC:
        sys.exit("mkiso: boot1.bin magic mismatch")
    loader = open(args.loader, "rb").read()
    loader_sectors = (len(loader) + SECTOR - 1) // SECTOR
    vbr = open(args.boot0vbr, "rb").read()
    if len(vbr) > VBR_MAX:
        sys.exit("mkiso: boot0vbr.bin (%d bytes) does not fit in a FAT32 VBR"
                 % len(vbr))

    fat_size = os.path.getsize(img)
    tail_lba = fat_size // SECTOR
    if tail_lba + BOOT1_SECTORS + loader_sectors > CHS_SECTORS:
        sys.exit("mkiso: the boot image (%d MiB) is larger than a BIOS can read "
                 "from an emulated disk (%d MiB)"
                 % (esp_mib, CHS_SECTORS * SECTOR // (1024 * 1024)))
    struct.pack_into("<Q", boot1, 4, tail_lba + BOOT1_SECTORS)
    struct.pack_into("<I", boot1, 12, loader_sectors)

    with open(img, "r+b") as f:
        f.seek(0)
        sector0 = bytearray(f.read(SECTOR))
        # The FAT32 jump (EB 58 90 on mkfs.fat) already lands at 0x5A; keep
        # the BPB intact and only drop the code and DAP in after it.
        vbr = bytearray(vbr)
        struct.pack_into("<Q", vbr, VBR_DAP_LBA_OFF, tail_lba)
        sector0[VBR_CODE_OFF:VBR_CODE_OFF + len(vbr)] = vbr
        f.seek(0)
        f.write(sector0)
        f.seek(0, os.SEEK_END)
        f.write(boot1)
        f.write(loader)
        if len(loader) % SECTOR:
            f.write(b"\0" * (SECTOR - len(loader) % SECTOR))
    return img, esp_mib, tail_lba


def main():
    ap = argparse.ArgumentParser(description=__doc__,
                                 formatter_class=argparse.RawTextHelpFormatter)
    ap.add_argument("--work", required=True)
    ap.add_argument("--root-dir", required=True)
    ap.add_argument("--rootfs-size", default="auto",
                    help="MiB for the ext4 rootfs image, or 'auto'")
    ap.add_argument("--boot0vbr", required=True, help="FAT VBR boot code")
    ap.add_argument("--boot1", required=True)
    ap.add_argument("--loader", required=True, help="BIOS loader image")
    ap.add_argument("--loader-efi", required=True)
    ap.add_argument("--kernel", required=True)
    ap.add_argument("--lua-dir", required=True)
    ap.add_argument("--defaults", required=True)
    ap.add_argument("--loader-conf", required=True)
    ap.add_argument("-o", "--output", required=True)
    args = ap.parse_args()

    if not os.path.isfile(os.path.join(args.root_dir, "boot", "kernel", "kernel")):
        sys.exit("mkiso: root tree lacks boot/kernel/kernel")

    work = os.path.abspath(args.work)
    shutil.rmtree(work, ignore_errors=True)
    os.makedirs(work)

    size_mib = None if str(args.rootfs_size) == "auto" else int(args.rootfs_size)
    rootfs_img, rootfs_mib = build_rootfs(work, args.root_dir, size_mib)
    boot_img, esp_mib, tail_lba = build_boot_fat(work, args, rootfs_img, rootfs_mib)

    stage = os.path.join(work, "iso")
    os.makedirs(stage)
    iso_boot = os.path.join(stage, "boot.img")
    os.replace(boot_img, iso_boot)
    os.remove(rootfs_img)  # it lives inside boot.img now

    run(["xorriso", "-as", "mkisofs", "-quiet",
         "-iso-level", "3", "-V", "PRISMOS",
         "-J", "-joliet-long", "-rational-rock",
         "-b", "boot.img", "-hard-disk-boot",
         "-eltorito-alt-boot",
         "-e", "boot.img", "-no-emul-boot",
         "-o", args.output, stage])
    print("mkiso: %s: rootfs %d MiB, boot image %d MiB (BIOS tail @ LBA %d)"
          % (args.output, rootfs_mib, esp_mib, tail_lba))


if __name__ == "__main__":
    main()
