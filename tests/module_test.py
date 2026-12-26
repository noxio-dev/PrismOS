#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
Boot the dev image under QEMU with each network card a module drives and check
the module system: loaded at boot for the card present, DHCP and a transfer
through it, unloaded and loaded again many times, and everything the kernel
must refuse.  One more machine takes a module that crashes.

    [ONLINE=1] tests/module_test.py build/prismos-dev.img [qemu]

The machines run at the same time.  ONLINE=1 adds an HTTPS download.
"""
import contextlib
import functools
import hashlib
import http.server
import io
import os
import re
import sys
import tempfile
import threading

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from boot_test import run_vm                         # noqa: E402
from dev_test import SHELL_PROMPT, verbose_variant   # noqa: E402
from qemu_common import kvm_flags                    # noqa: E402

GUEST = r"""#!/bin/sh
# moduletest DRIVER PORT MD5 CHECK...
D=$1; PORT=$2; SUM=$3; shift 3
W=/root/modtest; rm -rf $W; mkdir -p $W; cd $W
CC="gcc -O2 -Wall -Werror -ffreestanding -fno-pic -fno-pie -mcmodel=kernel -mno-red-zone -mgeneral-regs-only -fno-stack-protector -fno-asynchronous-unwind-tables -c"
check() {
	if (set -e; "$1") > $W/log 2>&1; then echo "MOD-OK $1"
	else echo "MOD-BAD $1"; tail -n 15 $W/log; fi
}
loaded() { grep -q "^$1 .* Live" /proc/modules; }
address() { i=0; while [ $i -lt 100 ]; do ifconfig | grep -q 10.0.2.15 && return 0; usleep 100000; i=$((i + 1)); done; return 1; }
get() { curl -sS -m 30 -o $1 http://10.0.2.2:$PORT/blob; }
refused() { if "$@" 2> err; then cat err; return 1; fi; cat err; }
at_boot() { loaded $D; lsmod | grep "^$D .* 1$"; dmesg | grep "kmod: $D loaded"; kmod auto -n | grep "/$D.kmod"; }
info() { modinfo $D | grep '^pci: '; modinfo hello | grep '^license: *GPL'; }
transfer() { address; get blob; md5sum blob | grep $SUM; ping -c 2 10.0.2.2; }
unload() { rmmod $D; if loaded $D; then false; fi; if ifconfig | grep 10.0.2.15; then false; fi; if get x; then false; fi; }
reload() { modprobe $D; modprobe $D; loaded $D; transfer; }
cycles() {
	rmmod $D; modprobe $D; rmmod $D
	a=$(awk '/MemFree/ { print $2 }' /proc/meminfo)
	i=0; while [ $i -lt 20 ]; do modprobe $D; rmmod $D; i=$((i + 1)); done
	b=$(awk '/MemFree/ { print $2 }' /proc/meminfo)
	echo "$a -> $b KiB"; test $((a - b)) -lt 1024
	modprobe $D; transfer
}
in_use() {
	(while :; do get y; done) > /dev/null 2>&1 & p=$!
	i=0; while [ $i -lt 6 ]; do usleep 300000; rmmod $D; usleep 50000; modprobe $D; i=$((i + 1)); done
	kill $p; wait $p || :; transfer
}
hello() {
	K=/lib/modules/$(uname -r)/hello.kmod
	insmod $K; loaded hello; dmesg | grep 'hello: loaded, up for'
	refused insmod $K; grep 'already loaded' err
	rmmod hello; dmesg | grep 'hello: goodbye'; refused rmmod hello
	refused rmmod nothing; refused modprobe nothing
}
not_root() {
	insmod $K0
	for c in "rmmod hello" "insmod $K0"; do
		if python3 -c 'import os, sys; os.setuid(1000); os.execvp(sys.argv[1], sys.argv[1:])' $c 2> err; then false; fi
		grep 'only root' err
	done
	loaded hello; rmmod hello
}
damaged() {
	head -c 2000 $K0 > short.kmod; refused insmod short.kmod
	sed 's/km_log/km_lag/g' $K0 > sym.kmod; refused insmod sym.kmod; dmesg | grep 'unknown symbol km_lag'
	sed 's/abi=1/abi=9/' $K0 > abi.kmod; refused insmod abi.kmod; dmesg | grep 'another module interface'
	refused insmod /bin/sh; refused insmod /etc/passwd
	if grep -E '^(hello|sym|abi)' /proc/modules; then false; fi
}
built_here() {
	printf '#include <prismos/module.h>\nKM_MODULE("fails", "x", "x");\nint km_init(void) { return -KM_EIO; }\nvoid km_exit(void) { }\n' > fails.c
	$CC fails.c -o fails.kmod; refused insmod fails.kmod; if grep fails /proc/modules; then false; fi
	printf '#include <prismos/module.h>\nKM_MODULE("stays", "x", "x");\nint km_init(void) { return 0; }\n' > stays.c
	$CC stays.c -o stays.kmod; insmod stays.kmod; refused rmmod stays; loaded stays
}
leaves_behind() {
	rmmod $D
	cat > leaky.c <<'EOF'
#include <prismos/module.h>
KM_MODULE("leaky", "x", "x");
static int send(void *d, const void *f, size_t n) { return 0; }
static long recv(void *d, void *b, size_t n) { return 0; }
static const struct km_netdev nd = { "leaky", 0, { 2, 0, 0, 0, 0, 1 }, send, recv };
int km_init(void) { return km_net_register(&nd); }
void km_exit(void) { }
EOF
	$CC leaky.c -o leaky.kmod; insmod leaky.kmod
	modprobe $D; lsmod | grep "^$D .* 0$"; rmmod $D  # the place is taken
	rmmod leaky; dmesg | grep 'leaky: left a network card'
	modprobe $D; transfer
}
https() { curl -sS -m 30 https://www.google.com/ | grep -i '<html'; }
crash() {
	cat > crash.c <<'EOF'
#include <prismos/module.h>
KM_MODULE("crash", "x", "x");
int km_init(void) { static const int k = 1; *(volatile int *)&k = 2; return 0; }
EOF
	$CC crash.c -o crash.kmod; insmod crash.kmod
}
K0=/lib/modules/$(uname -r)/hello.kmod
for c in "$@"; do check $c; done
echo "MOD-END"
"""

CHECKS = ("at_boot info transfer unload reload cycles in_use hello not_root damaged "
          "built_here leaves_behind").split()
CARDS = [("virtio-net-pci,disable-modern=on", "virtio_net"), ("e1000", "e1000"),
         ("e1000-82545em", "e1000"), ("e1000e", "e1000")]


class Quiet(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *args):
        pass


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    build = os.path.dirname(os.path.abspath(sys.argv[1]))
    image = verbose_variant(build, int(os.environ.get("DEV_ROOT_SIZE", "2048")),
                            {"usr/bin/moduletest": GUEST})
    qemu = sys.argv[2] if len(sys.argv) > 2 else "qemu-system-x86_64"
    checks = CHECKS + (["https"] if os.environ.get("ONLINE") else [])

    def boot(card, args, expect):
        cmd = [qemu] + kvm_flags() + [
            "-snapshot", "-m", "768M", "-smp", "2", "-display", "none", "-no-reboot",
            "-chardev", "stdio,id=ser,signal=off", "-serial", "chardev:ser",
            "-netdev", "user,id=net0", "-device", card + ",netdev=net0",
            "-device", "ahci,id=ahci0",
            "-drive", "id=boot,file=%s,format=raw,if=none" % image,
            "-device", "ide-hd,drive=boot,bus=ahci0.0"]
        return run_vm(cmd, [(SHELL_PROMPT, "moduletest " + args + "\r", 1)],
                      [expect], 150, autologin=True)[0]

    with tempfile.TemporaryDirectory() as tmp:
        blob = os.urandom(8 << 20)
        with open(os.path.join(tmp, "blob"), "wb") as f:
            f.write(blob)
        srv = http.server.ThreadingHTTPServer(
            ("127.0.0.1", 0), functools.partial(Quiet, directory=tmp))
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        common = " %d %s " % (srv.server_port, hashlib.md5(blob).hexdigest())
        texts = {}
        jobs = [(card, drv + common + " ".join(checks), "MOD-END") for card, drv in CARDS]
        jobs.append(("virtio-net-pci,disable-modern=on,mac=52:54:00:12:34:99",
                     "virtio_net" + common + "crash", "[crash+0x"))
        with contextlib.redirect_stdout(io.StringIO()):
            ts = [threading.Thread(target=lambda j=j: texts.__setitem__(j[0], boot(*j))) for j in jobs]
            for t in ts:
                t.start()
            for t in ts:
                t.join()
        srv.shutdown()

    failed = False
    for card, args, expect in jobs:
        text = texts.get(card, "")
        good = set(re.findall(r"MOD-OK (\w+)", text))
        if expect == "MOD-END":
            bad = [c for c in checks if c not in good]
            print("%-36s %d/%d checks passed" % (card, len(checks) - len(bad), len(checks)))
        else:
            bad = [] if expect in text else ["crash"]
            print("%-36s %s" % ("a module that crashes", "not named in the panic" if bad else "named in the panic"))
        if bad:
            failed = True
            print("  FAIL:", *bad)
            print("  | " + "\n  | ".join(text.splitlines()[-60:]))
    sys.exit(failed)


if __name__ == "__main__":
    main()
