#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
PrismOS makes a PrismOS disk image: a second disk brings the root tree and the
loaders, tools/mkimage.py runs in the guest with PrismOS's mke2fs, debugfs,
mkfs.fat and mtools, and the image that comes back is checked and booted here,
BIOS and UEFI.  Then tools/mkiso.py makes the live ISO there (xorriso), which
tests/iso_test.py boots.  Without the Alpine tree (/usr/linux) unless FULL=1.

With SOURCE=1 the disk brings no kernel, no module and no loader: the working
tree is in the guest, which builds them first (make), the kernel that boots here
must be that one and its modules must bring the network up.  The rest of the
root tree still comes from Linux.  The kernel, the modules and the loader are left in
build/selfbuild, for tests/module_test.py (FROM=build/selfbuild).  With OVERLAY
the programs of the new image come from there too (tests/bootstrap_test.py).

    tests/image_on_prismos_test.py build/prismos-dev.img [qemu [ovmf_code ovmf_vars]]
"""
import concurrent.futures
import contextlib
import glob
import io
import os
import re
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from boot_test import run_vm                         # noqa: E402
from dev_test import SHELL_PROMPT                    # noqa: E402
from kernel_on_prismos_test import LOADER, sources   # noqa: E402
from qemu_common import kvm_flags                    # noqa: E402
from rustc_test import run                           # noqa: E402

REPO = os.path.dirname(HERE)
FULL = os.environ.get("FULL") == "1"
SOURCE = os.environ.get("SOURCE") == "1"
ROOT_MIB = 1536 if FULL else 768
MAKE = """export HOME=/root CARGO_TERM_COLOR=never
cd /root/PrismOS; ls build 2>/dev/null
for what in kernel modules "%s"; do
    time make $what >/tmp/out 2>&1 ||
        { tail -40 /tmp/out; echo "make: FAIL"; echo "image: the end"; exit 1; }
done
echo "running: $(uname -v)"
cd build && ls -l kernel %s
ls -l modules/*.kmod
cp kernel /mnt/root/boot/kernel/kernel && cp modules/*.kmod /mnt/root/usr/lib/modules/*/ && mkdir -p /mnt/esp/EFI/BOOT &&
    cp loader.efi /mnt/esp/EFI/BOOT/BOOTX64.EFI && cp *.bin loader.efi /mnt &&
    cp ../sys/include/prism.inc /mnt && cp -r ../tools ../sys/boot/lua ../sys/boot/conf /mnt && echo "make: ok"
cd /mnt
""" % (" ".join("build/" + f for f in LOADER), " ".join(LOADER))
SCRIPT = """#!/bin/sh
mkdir -p /mnt; mount -t ext4 disk1 /mnt && cd /mnt || { echo "image: the end"; exit 1; }
%smkdir tmp; export TMPDIR=/mnt/tmp
time python3 tools/mkimage.py --inc prism.inc --boot0 boot0.bin --boot1 boot1.bin \\
    --loader loader.bin --esp-dir esp --root-dir root --root-size %d --swap-size 0 -o new.img
[ $? = 0 ] && echo "mkimage: ok"
time python3 tools/mkiso.py --work iso --root-dir root --boot0vbr boot0vbr.bin --boot1 boot1.bin \
    --loader loader.bin --loader-efi loader.efi --kernel root/boot/kernel/kernel --lua-dir lua \
    --defaults conf/defaults-loader.conf --loader-conf conf/loader.conf -o new.iso
[ $? = 0 ] && echo "mkiso: ok"
grep -E 'MemFree|OomKills' /proc/meminfo
cd /; umount /mnt; sync
echo "image: the end"
""" % (MAKE if SOURCE else "", ROOT_MIB)


def sh(*argv, **kw):
    return subprocess.run(argv, check=True, **kw)


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    build = os.path.dirname(os.path.abspath(sys.argv[1]))
    qemu = sys.argv[2] if len(sys.argv) > 2 else "qemu-system-x86_64"
    with tempfile.TemporaryDirectory(dir=build, prefix="image-test.") as tmp:  # GiBs: not /tmp
        tree, disk = os.path.join(tmp, "tree"), os.path.join(tmp, "disk.img")
        os.mkdir(tree)
        shutil.copytree(os.path.join(build, "root"), os.path.join(tree, "root"), symlinks=True,
                        ignore=lambda d, _: [] if FULL or d != os.path.join(build, "root", "usr")
                        else ["linux"])
        if os.environ.get("OVERLAY"):  # the image's programs too, not only those that make it
            for path, _, files in os.walk(os.environ["OVERLAY"]):
                for f in files:
                    there = os.path.join(tree, "root", os.path.relpath(os.path.join(path, f), os.environ["OVERLAY"]))
                    if os.path.isfile(there) and not os.path.islink(there):
                        shutil.copy2(os.path.join(path, f), there)
        with open(os.path.join(tree, "root", "boot", "loader.conf"), "a") as f:
            f.write('\nkernel_options="-v"\n')
        ks = os.path.join(tree, "root", "etc", "keyboard-setup")
        with open(ks, "w") as f:
            f.write("#!/bin/sh\nexit 0\n")
        os.chmod(ks, 0o755)
        if SOURCE:
            os.remove(os.path.join(tree, "root", "boot", "kernel", "kernel"))
            for f in glob.glob(os.path.join(tree, "root/usr/lib/modules/*/*.kmod")):
                os.remove(f)
        else:
            shutil.copytree(os.path.join(build, "esp"), os.path.join(tree, "esp"))
            os.mkdir(os.path.join(tree, "tools"))
            for f in "mkimage.py", "mkiso.py":
                shutil.copy(os.path.join(REPO, "tools", f), os.path.join(tree, "tools"))
            shutil.copy(os.path.join(REPO, "sys", "include", "prism.inc"), tree)
            for d in "lua", "conf":
                shutil.copytree(os.path.join(REPO, "sys", "boot", d), os.path.join(tree, d))
            for f in "boot0.bin", "boot0vbr.bin", "boot1.bin", "loader.bin", "loader.efi":
                shutil.copy(os.path.join(build, f), tree)
        sh("mke2fs", "-q", "-t", "ext4", "-E", "root_owner=0:0", "-d", tree, disk,
           "%dM" % (9216 if FULL else 5120))
        shutil.rmtree(tree)

        os.environ.setdefault("TEST_TIMEOUT", "1500" if SOURCE else "400")
        text, missing = run(sys.argv, "mke2fs", SCRIPT, sources() if SOURCE else {},
                            "image: the end", more=[
            "-drive", "id=out,file=%s,format=raw,if=none,snapshot=off" % disk,
            "-device", "ide-hd,drive=out,bus=ahci0.1"])
        if missing or "mkimage: ok" not in text or "mkiso: ok" not in text or SOURCE and "make: ok" not in text:
            sys.exit("\nFAIL: %smkimage.py or mkiso.py on PrismOS" % ("make, " if SOURCE else ""))
        subprocess.run(["e2fsck", "-fn", disk], check=True)
        image = os.path.join(tmp, "new.img")
        iso = os.path.join(tmp, "new.iso")
        for f in image, iso:
            sh("debugfs", "-R", "dump /%s %s" % (os.path.basename(f), f), disk, stderr=subprocess.DEVNULL)
        for f in LOADER if SOURCE else ():
            sh("debugfs", "-R", "dump /%s %s" % (f, os.path.join(tmp, f)), disk, stderr=subprocess.DEVNULL)
        os.remove(disk)
        lba = int(re.search(r"root @ LBA (\d+)", text[text.rindex("ESP @ LBA"):])[1])
        sh("e2fsck", "-fn", "%s?offset=%d" % (image, lba * 512))
        esp = os.path.join(tmp, "esp.img")
        with open(image, "rb") as f, open(esp, "wb") as out:
            f.seek(2048 * 512)
            out.write(f.read((lba - 4096 - 2048) * 512))
        sh("fsck.fat", "-n", esp)

        up = "up as 0"
        if SOURCE:  # the version the new kernel must give, from the file in the image
            out = os.path.join(build, "selfbuild")
            shutil.rmtree(out, ignore_errors=True)
            os.mkdir(out)
            for f in LOADER:
                shutil.move(os.path.join(tmp, f), out)
            new = os.path.join(out, "kernel")
            version = os.listdir(os.path.join(build, "root/usr/lib/modules"))[0]
            for path, to in (("/boot/kernel/kernel", new),
                             *(("/usr/lib/modules/%s/%s" % (version, m), os.path.join(out, m))
                               for m in map(os.path.basename, glob.glob(
                                   os.path.join(build, "modules/*.kmod"))))):
                sh("debugfs", "-R", "dump %s %s" % (path, to),
                   "%s?offset=%d" % (image, lba * 512), stderr=subprocess.DEVNULL)
            stamp = rb"#\d+ \w{3}, \d+ \w{3} \d{4} \d\d:\d\d:\d\d [+-]\d{4}"
            with open(new, "rb") as f:
                new = re.search(stamp, f.read())[0].decode()
            with open(os.path.join(build, "kernel"), "rb") as f:
                here = re.search(stamp, f.read())[0].decode()
            print("\nkernel made on Linux: %s\nkernel made on PrismOS: %s" % (here, new))
            if new == here:
                sys.exit("FAIL: the image has the kernel of Linux")
            up += " on " + new

        base = [qemu] + kvm_flags() + [
            "-snapshot", "-m", "1024M", "-smp", "2", "-display", "none", "-no-reboot",
            "-chardev", "stdio,id=ser,signal=off", "-serial", "chardev:ser",
            "-device", "ahci,id=ahci0", "-drive", "id=boot,file=%s,format=raw,if=none" % image,
            "-device", "ide-hd,drive=boot,bus=ahci0.0", "-netdev", "user,id=net0"]
        # each machine has a card another module drives
        kinds = {"bios": base + ["-device", "virtio-net-pci,disable-modern=on,netdev=net0"]}
        cards = {"bios": "virtio_net", "uefi": "e1000"}
        if len(sys.argv) > 4 and all(map(os.path.exists, sys.argv[3:5])):
            nvram = os.path.join(tmp, "vars.fd")
            shutil.copy(sys.argv[4], nvram)
            kinds["uefi"] = base + [
                "-device", "e1000,netdev=net0",
                "-drive", "if=pflash,format=raw,readonly=on,file=" + sys.argv[3],
                "-drive", "if=pflash,format=raw,file=" + nvram]

        def boot(kind):
            # the session of the desktop: seconds after the prompt, and it must stay
            ask = 'sleep 20; pidof Xorg >/dev/null && echo "X is" up; echo "up as $(id -u) on $(uname -v)"; echo "has $(cut -d" " -f1 /proc/modules)"\r'
            return run_vm(kinds[kind], [(SHELL_PROMPT, ask, 1)],
                          ["PrismOS loader (%s)" % kind, "X is up", up, "has " + cards[kind],
                           "10.0.2.15 from DHCP"], 120, autologin=True)

        with contextlib.redirect_stdout(io.StringIO()), \
                concurrent.futures.ThreadPoolExecutor() as pool:
            done = dict(zip(kinds, pool.map(boot, kinds)))
        bad = 0
        for kind, (text, missing) in done.items():
            if missing:
                print(text)
            print("\nimage made on PrismOS%s, %s: %s" % (
                " from source" * SOURCE, kind, "FAIL, no " + ", ".join(missing) if missing
                else "boots, logs in, network through " + cards[kind]))
            bad += bool(missing)
        print("the ISO made on PrismOS:", flush=True)
        bad += subprocess.run([sys.executable, "-u", os.path.join(HERE, "iso_test.py"), iso, qemu,
                               *sys.argv[3:5]]).returncode != 0
        sys.exit(bool(bad))


if __name__ == "__main__":
    main()
