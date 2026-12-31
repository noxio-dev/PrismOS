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
import lzma
import glob
import os
import shutil
import subprocess
import sys
import tarfile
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
    # posix_spawn in libc.a has a "push foo@GOTPCREL(%rip)", which ld made a call
    ("(cd /tmp && G=$(echo /usr/lib/gcc/x86_64-prismos/*) && gcc -c /root/spawn.c && " + LDF +
     " -o sp /usr/lib/Scrt1.o /usr/lib/crti.o $G/crtbeginS.o spawn.o --start-group "
     "/usr/lib/libc.a $G/libgcc.a --end-group $G/crtendS.o /usr/lib/crtn.o && ./sp)",
     "static program: spawned, status 0"),
    # phase 5.2: native gcc -- source to running program on the target alone.
    # The messages are in the source files, not in the typed commands.
    ("gcc --version | head -1", "gcc"),
    ("(cd /tmp && gcc -o hg /usr/share/prismos/selfhost/hello-gcc.c && ./hg)",
     "native gcc compiled this on PrismOS (argc=1)"),
    ("(cd /tmp && g++ -o hx /usr/share/prismos/selfhost/hello-gxx.cpp && ./hx)",
     "native g++ compiled this on PrismOS (caught 42)"),
    # -static makes a static PIE (tools/gcc-specs.sh): threads, __thread, C++ exceptions
    ("(cd /tmp && gcc -static -o ss /root/spawn.c && ./ss && echo STATIC_SPAWN_$((40+2)))", "STATIC_SPAWN_42"),
    ("(cd /tmp && gcc -static -o st /root/threads.c && ./st && readelf -l st | grep -c INTERP)",
     "static threads: apart"),
    ("(cd /tmp && g++ -static -o sx /usr/share/prismos/selfhost/hello-gxx.cpp && ./sx && echo STATIC_CXX_$((40+2)))",
     "STATIC_CXX_42"),
    ("(cd /tmp && gcc -static-pie -o sp2 /root/threads.c && ./sp2 && echo STATIC_PIE_$((40+2)))", "STATIC_PIE_42"),
    ("(cd /tmp && gcc -o ft /root/first-touch.c && ./ft)", "first touch: ok"),
    # GCC generates its table of options with this
    ("echo c++ | awk '{ gsub(\"\\\\+\", \"\\\\+\"); print \"awk: \" $0 }'", "awk: c\\+\\+"),
    ("make -s -f /root/wildcard.mk", "wildcard: [/root/wildcard.mk] []"),
    ("(cd /tmp && tar xf /root/old.tar.xz && cat old/file)", "from an old xz archive"),
    ("bash /root/heredoc.sh", "here-documents: 9001 60001"),
    ("date -u -d '2026-12-26 +1 day' '+%F day %j'", "2026-12-27 day 361"),
    ("date -u -d '1960-02-29 01:02:03' +%s", "-310517877"),
    ("TZ=CET-1CEST,M3.5.0,M10.5.0/3 date -d '2026-07-01 12:00' '+%s %Z'", "1782900000 CEST"),
    ("(mkdir -p /tmp/fx && cd /tmp/fx && touch a.c && find . -name '*.c' -exec true {} \\; 2>&1 | wc -c | sed 's/^/find wrote /')",
     "find wrote 0"),
    ("TZ=CET-1CEST,M3.5.0,M10.5.0/3 python3 -c 'import time; t = time.localtime(1782900000); "
     "print(\"python:\", t.tm_yday, t.tm_hour, t.tm_zone, int(time.mktime(t)))'", "python: 182 12 CEST 1782900000"),
    ("(cd /tmp && gcc -o tz /root/zones.c && ./tz)", "zones: bc21 0 wrong"),
    # the times of a file named from an open directory, as cp -a sets them
    ("(mkdir -p /tmp/at/d && python3 -c 'import os; f = os.open(\"/tmp/at\", os.O_RDONLY); os.utime(\"d\", (7, 7), dir_fd=f); "
     "print(\"times at\", int(os.stat(\"/tmp/at/d\").st_mtime))')", "times at 7"),
    # a file of the disk keeps its data while it is open, its name gone: bash's long here-documents
    ("(exec 3<> /root/gone; seq 9000 >&3; exec 4< /root/gone; rm /root/gone; echo \"gone: $(wc -l <&4) lines\")", "gone: 9000 lines"),
    # a program opens its own pipes by name
    ("bash -c 'diff <(seq 3) <(seq 4); echo done > >(tr a-z A-Z); wait $!'", "> 4"),
    ("(cd /tmp && gcc -O2 -o sig /root/signals.c && ./sig)", "signals while computing: ok"),
    ("(cd /tmp && gcc -o lim /root/limits.c && ./lim)", "limits: 4096 9223372036854775807"),
    ("(cd /tmp && gcc -O2 -o qs /root/sorted.c && ./qs)", "sorted input: ok"),
    # st_dev: the same inode number on two file systems is not the same file
    ("[ $(stat -c %d /) != $(stat -c %d /tmp) ] && [ $(stat -c %d /) = $(stat -c %d /usr/bin/sh) ] && echo DEVS_$((40+2))",
     "DEVS_42"),
    ("(cd /tmp && perl -MPOSIX -MCwd -MEncode -MData::Dumper -e "
     "'printf \"perl: %s %d %s\\n\", getcwd(), floor(41.5) + 1, length decode(\"UTF-8\", \"\\xc3\\xa9\")')", "perl: /tmp 42 1"),
    ("(mkdir -p /tmp/ti && cd /tmp/ti && printf 'tiny|a small one,\\n\\tam, cols#42, bel=^G,\\n' > t.ti && "
     "tic -o . t.ti && ls t | sed 's/^/entry: /')", "entry: tiny"),
]

# Longer than one write to a pipe used to be, and than a pipe holds.
HEREDOC = r"""n() { x=$(printf '%*s' $1 ''); wc -c <<EOF
$x
EOF
}
echo "here-documents: $(n 9000) $(n 60000)"
"""

# qsort of what is already in order (ld sorts a program's relocations): it took
# hours, and a stack frame per element.
SORTED = r"""#include <stdio.h>
#include <stdlib.h>
static long v[250000];
static int by_value(const void *a, const void *b) {
    long x = *(const long *)a, y = *(const long *)b;
    return (x > y) - (x < y);
}
int main(void) {
    long n = sizeof v / sizeof *v, bad = 0;
    for (int shape = 0; shape < 4; shape++) {
        for (long i = 0; i < n; i++) v[i] = shape == 0 ? i : shape == 1 ? n - 1 - i : shape == 2 ? i * 7919 % n : i / 9;
        qsort(v, n, sizeof *v, by_value);
        for (long i = 0; i < n; i++) bad += v[i] != (shape == 3 ? i / 9 : i);
    }
    puts(bad ? "sorted input: wrong" : "sorted input: ok");
}
"""

# A program that makes no system call still gets its signals, and finds its
# integer, vector and x87 registers as it left them.
SIGNALS = r"""#include <signal.h>
#include <stdio.h>
#include <sys/time.h>
static volatile sig_atomic_t hits;
static volatile double sink;
static volatile unsigned long seed = 42;
static void on_alarm(int sig) {
    for (int i = 1; i < 50; i++) sink = sink / i + 1.5 * sig;
    hits++;
}
static __attribute__((noinline)) double work(void) {
    unsigned long a = seed, b = 3, c = 5, d = 7, e = 11, f = 13;
    double x = 1, y = 2;
    long double z = 3;
    for (int i = 1; i < 20000; i++) {
        a = a * 6364136223846793005UL + b; b ^= a >> 7; c += b * d; d = (d << 9 | d >> 55) ^ c;
        e -= d; f = f * 31 + e; x = x * 0.5 + (double)(f & 255); y += x / i; z = z * 0.75L + y;
    }
    return x + y + (double)z + (double)((a ^ b ^ c ^ d ^ e ^ f) >> 12);
}
int main(void) {
    struct itimerval every = {{0, 10000}, {0, 10000}};
    double want = work();
    long bad = 0, n = 0;
    signal(SIGALRM, on_alarm);
    setitimer(ITIMER_REAL, &every, 0);
    for (; hits < 100 && n < 200000; n++) bad += work() != want;
    printf("signals while computing: %s (%d signals, %ld bad results)\n",
           hits >= 100 && !bad ? "ok" : "FAILED", (int)hits, bad);
    return 0;
}
"""

# localtime and mktime on each side of the changes to and from summer time; the
# number is what the same program prints with glibc.
ZONES = r"""#include <stdio.h>
#include <stdlib.h>
#include <time.h>
int main(void) {
    const char *zones[] = {"UTC0", "CET-1CEST,M3.5.0,M10.5.0/3", "EST5EDT,M3.2.0,M11.1.0",
                           "AEST-10AEDT,M10.1.0,M4.1.0/3", "<+0530>-5:30", "XXX3YYY,J60,J300", "XXX3YYY,59,300"};
    unsigned sum = 5381;
    int wrong = 0;
    for (int z = 0; z < 7; z++) {
        setenv("TZ", zones[z], 1);
        tzset();
        for (time_t t = 0; t < 4000000000; t += 86400 / 2 + 1800) {
            struct tm a, b;
            localtime_r(&t, &a);
            b = a;
            b.tm_wday = b.tm_yday = -1;
            wrong += mktime(&b) != t || b.tm_yday != a.tm_yday || b.tm_wday != a.tm_wday;
            sum = sum * 33 + a.tm_year; sum = sum * 33 + a.tm_yday; sum = sum * 33 + a.tm_wday;
            sum = sum * 33 + a.tm_mon * 31 + a.tm_mday; sum = sum * 33 + a.tm_hour * 60 + a.tm_min + a.tm_isdst;
        }
    }
    printf("zones: %x %d wrong\n", sum & 0xffff, wrong);
    return 0;
}
"""

# gcc's limits.h goes on to the C library's.
LIMITS = """#include <limits.h>
#include <stdio.h>
int main(void) { printf("limits: %d %ld\\n", PATH_MAX, SSIZE_MAX); return 0; }
"""

# $(wildcard) names only files that exist.
WILDCARD = """all:
	@echo "wildcard: [$(wildcard /root/wild*.mk)] [$(wildcard /root/none /root/none* /none/*)]"
"""


def old_archive():
    """An .tar.xz in the format before POSIX, as GNU still publishes them."""
    data = b"from an old xz archive\n"
    info = tarfile.TarInfo("old/file")
    info.size = len(data)
    head = bytearray(info.tobuf(tarfile.USTAR_FORMAT))
    head[257:265] = bytes(8)
    head[148:156] = b" " * 8
    head[148:156] = b"%06o\0 " % sum(head)
    return lzma.compress(bytes(head) + data.ljust(512, b"\0") + bytes(1024))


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



SPAWN = """#include <spawn.h>
#include <stdio.h>
#include <sys/wait.h>
int main(void)
{
	char *argv[] = {"true", 0};
	pid_t pid;
	int st = -1;
	if (posix_spawn(&pid, "/usr/bin/true", 0, 0, argv, argv + 1) == 0)
		waitpid(pid, &st, 0);
	printf("static program: spawned, status %d\\n", st);
	return st;
}
"""


THREADS = """#include <pthread.h>
#include <stdio.h>
static __thread int a;
static int *volatile there;
static void *run(void *arg) { there = &a; return arg; }
int main(void)
{
	pthread_t t;
	int *volatile here = &a;
	if (pthread_create(&t, 0, run, 0) || pthread_join(t, 0))
		return 1;
	puts(here == there ? "static threads: shared" : "static threads: apart");
	return here == there;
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
        # a std with other hashes in its names takes the place of the image's: rustc wants one
        for std in glob.glob(os.path.join(os.environ["OVERLAY"], "usr/lib/rustlib/*/lib")):
            shutil.rmtree(os.path.join(vroot, os.path.relpath(std, os.environ["OVERLAY"])), ignore_errors=True)
        for path, _, files in os.walk(os.environ["OVERLAY"]):  # never through a link, it would be BusyBox
            for f in files:
                there = os.path.join(vroot, os.path.relpath(os.path.join(path, f), os.environ["OVERLAY"]))
                if os.path.islink(there):
                    os.remove(there)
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
                            {"root/first-touch.c": FIRST_TOUCH, "root/wildcard.mk": WILDCARD, "root/heredoc.sh": HEREDOC,
                             "root/limits.c": LIMITS, "root/sorted.c": SORTED, "root/signals.c": SIGNALS, "root/zones.c": ZONES, "root/spawn.c": SPAWN, "root/threads.c": THREADS,
                             "root/old.tar.xz": old_archive()})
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