#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
Phase 4.5 test: boot build/prismos-dev.img under QEMU and check, from the
guest's own shell, that the sysroot is embedded in the root file system:
headers, the crt sandwich, libc.a, libgcc and crtbegin/crtend, and the
marker file phase 5 reads -- and (phase 5.1) that the native `as` and `ld`
assemble and link a program on the target, with and without libc -- and
(phase 5.2) that the native `gcc` / `g++` compile, link and run a C and a C++
program on the target.

    tests/dev_test.py build/prismos-dev.img [qemu]
"""
import os
import shutil
import subprocess
import sys
import tempfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from boot_test import run_vm                         # noqa: E402
from qemu_common import kvm_flags                    # noqa: E402

# /etc/profile sets PS1='[$USER@$(hostname) $(_pwd)]$ ': root in / home is "~"
# (boot_test's "prism$ " is the kernel shell's prompt, not ash's).
SHELL_PROMPT = "~]$ "

# Each check prints TOKEN_$((40+2)) and expects TOKEN_42: the console echoes
# the typed command line, so a token spelled out in the command itself would
# satisfy the expectation even when the test failed.
LDF = ("ld -m elf_x86_64 -pie --no-dynamic-linker -z separate-code "
       "-z max-page-size=4096 -z noexecstack -z norelro -e _start")

CHECKS = [
    # (command, expected output)
    ("cat /usr/share/prismos/dev-image", "sysroot=/"),
    ("test -f /usr/include/stdio.h && echo H_STDIO_$((40+2))", "H_STDIO_42"),
    ("test -f /usr/include/unistd.h && echo H_UNISTD_$((40+2))", "H_UNISTD_42"),
    ("test -f /usr/include/linux/input.h && echo H_LINUX_$((40+2))", "H_LINUX_42"),
    ("test -f /usr/lib/libc.a && echo LIBC_A_$((40+2))", "LIBC_A_42"),
    ("test -f /usr/lib/Scrt1.o && test -f /usr/lib/crti.o "
     "&& test -f /usr/lib/crtn.o && echo CRT_$((40+2))", "CRT_42"),
    ("ls /usr/lib/gcc/x86_64-prismos/*/libgcc.a >/dev/null && echo LIBGCC_$((40+2))",
     "LIBGCC_42"),
    ("ls /usr/lib/gcc/x86_64-prismos/*/crtbeginS.o "
     "/usr/lib/gcc/x86_64-prismos/*/crtendS.o >/dev/null && echo CRTBE_$((40+2))",
     "CRTBE_42"),
    ("ls /usr/include/c++/*/iostream >/dev/null && echo CXXINC_$((40+2))", "CXXINC_42"),
    # the everyday half still works on the bigger root
    ("ls /usr/lib/ld.so /usr/lib/libc.so >/dev/null && echo DYN_$((40+2))", "DYN_42"),
    ("cxxtest", "25/25"),
    # phase 5.1: native binutils -- assemble and link on the target itself.
    # The proof's message is not in the typed commands (the console echoes
    # them), so seeing it means the program really ran.
    # (in a subshell: a bare `cd /tmp` would change the shell's prompt, and
    # the test waits for the home directory's "~]$ ")
    ("(cd /tmp && as -o h.o /usr/share/prismos/selfhost/hello.s && " + LDF +
     " -o h h.o && ./h)", "assembled and linked on PrismOS"),
    ("(cd /tmp && G=$(echo /usr/lib/gcc/x86_64-prismos/*) && " + LDF +
     " -o hl /usr/lib/Scrt1.o /usr/lib/crti.o $G/crtbeginS.o "
     "/usr/share/prismos/selfhost/hello-libc.o --start-group /usr/lib/libc.a "
     "$G/libgcc.a --end-group $G/crtendS.o /usr/lib/crtn.o && ./hl)",
     "native ld linked libc.a (argc=1)"),
    # phase 5.2: native gcc -- source to running program on the target alone.
    # The messages are in the source files, not in the typed commands.
    ("gcc --version | head -1", "gcc"),
    ("(cd /tmp && gcc -o hg /usr/share/prismos/selfhost/hello-gcc.c && ./hg)",
     "native gcc compiled this on PrismOS (argc=1)"),
    ("(cd /tmp && g++ -o hx /usr/share/prismos/selfhost/hello-gxx.cpp && ./hx)",
     "native g++ compiled this on PrismOS (caught 42)"),
    ("(cd /tmp && gcc -o ft /root/first-touch.c && ./ft)", "first touch: ok"),
]

# A page whose first touch is a system call's: zero around what the call wrote,
# not executable, and given back.
FIRST_TOUCH = r"""#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>
enum { PAGES = 1024 };
static long memfree(void)
{
	static char b[4096];
	int f = open("/proc/meminfo", O_RDONLY), n = read(f, b, sizeof b - 1);
	b[n > 0 ? n : 0] = 0;
	close(f);
	return atol(strstr(b, "MemFree:") + 8);
}
static int round_(int zero)
{
	int bad = 0;
	char *p = mmap(0, PAGES * 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	for (int i = 0; i < PAGES; i++) read(zero, p + i * 4096, 1);
	for (int i = 0; i < PAGES * 4096; i++) bad += p[i] != 0;
	munmap(p, PAGES * 4096);
	return bad;
}
int main(void)
{
	int zero = open("/dev/zero", O_RDONLY), bad = round_(zero), st = 0, fd[2];
	memfree();
	long before = memfree();
	for (int i = 0; i < 4; i++) bad += round_(zero);
	long lost = before - memfree();
	char *code = mmap(0, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	pipe(fd);
	write(fd[1], "\xc3", 1);	/* ret */
	read(fd[0], code, 1);
	if (fork() == 0) { ((void (*)(void))code)(); _exit(0); }
	wait(&st);
	int nx = WIFSIGNALED(st) && WTERMSIG(st) == SIGSEGV;
	int ok = !bad && lost < 8192 && nx;
	printf("first touch: %s (%d stray bytes, %ld KiB lost, %s)\n", ok ? "ok" : "BAD", bad, lost,
	       nx ? "not executable" : "EXECUTABLE");
	return !ok;
}
"""



def verbose_variant(build, root_size, scripts=None):
    """The dev image as built boots with kernel_options="splash": the console
    is the framebuffer only, so the keyboard menu of /etc/rc waits for a key
    on a screen nobody drives and the serial line stays silent.  Like
    boot_test, rebuild the same tree with kernel_options="-v" (console on the
    serial line too)."""
    vroot = os.path.join(build, "root-dev-verbose")
    img = os.path.join(build, "prismos-dev-verbose.img")
    if os.path.exists(vroot):
        shutil.rmtree(vroot)
    shutil.copytree(os.path.join(build, "root-dev"), vroot, symlinks=True)
    conf = os.path.join(vroot, "boot", "loader.conf")
    with open(conf) as f:
        lines = [l for l in f if not l.lstrip().startswith("kernel_options")]
    with open(conf, "w") as f:
        f.writelines(lines)
        f.write('\n# dev test: verbose boot, console on the serial line\n'
                'kernel_options="-v"\n')
    # /etc/keyboard-setup reads the menu answer from the console, i.e. the
    # QEMU display's keyboard (tty0), never from the serial line: headless it
    # blocks init forever.  The test tree gets a no-op in its place.
    ks = os.path.join(vroot, "etc", "keyboard-setup")
    with open(ks, "w") as f:
        f.write("#!/bin/sh\n# dev test: no interactive keymap menu\nexit 0\n")
    os.chmod(ks, 0o755)
    # more files for the guest: {path in the image: content}
    for path, text in (scripts or {}).items():
        os.makedirs(os.path.dirname(os.path.join(vroot, path)), exist_ok=True)
        with open(os.path.join(vroot, path), "wb") as f:
            f.write(text if isinstance(text, bytes) else text.encode())
        os.chmod(os.path.join(vroot, path), 0o755)
    # a tree laid over the image (build/selflibc/overlay: the libc PrismOS built)
    if os.environ.get("OVERLAY"):
        shutil.copytree(os.environ["OVERLAY"], vroot, symlinks=True, dirs_exist_ok=True)
    mkimage = os.path.join(os.path.dirname(os.path.abspath(__file__)),
                           "..", "tools", "mkimage.py")
    subprocess.run([sys.executable, mkimage,
                    "--boot0", os.path.join(build, "boot0.bin"),
                    "--boot1", os.path.join(build, "boot1.bin"),
                    "--loader", os.path.join(build, "loader.bin"),
                    "--esp-dir", os.path.join(build, "esp"),
                    "--root-dir", vroot, "--root-size", str(root_size),
                    "-o", img], check=True)
    return img


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    build = os.path.dirname(os.path.abspath(sys.argv[1]))
    image = verbose_variant(build, int(os.environ.get("DEV_ROOT_SIZE", "2048")),
                            {"root/first-touch.c": FIRST_TOUCH})
    qemu = sys.argv[2] if len(sys.argv) > 2 else "qemu-system-x86_64"
    tmp = tempfile.mkdtemp()
    disk = os.path.join(tmp, "disk.img")
    shutil.copyfile(image, disk)
    cmd = [qemu] + kvm_flags() + [
        "-m", "256M", "-display", "none", "-no-reboot",
        "-chardev", "stdio,id=ser,signal=off", "-serial", "chardev:ser",
        "-device", "ahci,id=ahci0",
        "-drive", "id=boot,file=%s,format=raw,if=none" % disk,
        "-device", "ide-hd,drive=boot,bus=ahci0.0"]
    steps = [(SHELL_PROMPT, c + "\r", 0.3, i + 1)
             for i, (c, _) in enumerate(CHECKS)]
    expect = [e for _, e in CHECKS]
    _, missing = run_vm(cmd, steps, expect, 300, autologin=True)
    shutil.rmtree(tmp, ignore_errors=True)
    if missing:
        print("\nFAIL, missing:", *missing, sep="\n  ")
        sys.exit(1)
    print("\ndev image: %d/%d checks passed" % (len(CHECKS), len(CHECKS)))


if __name__ == "__main__":
    main()