#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
The dev image's cargo, under QEMU with the kernel of build/kernel: a project
with a library beside it and a build script is built, run, tested and built
again.  ONLINE=1 adds a crate from crates.io.
(sh usr/ports/rustc/build.sh stage cargo, make dev.)

    tests/cargo_test.py build/prismos-dev.img [qemu]
"""
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from rustc_test import run                           # noqa: E402

FILES = {
    "root/app/Cargo.toml": """[package]
name = "app"
version = "0.1.0"
edition = "2021"

[dependencies]
words = { path = "../words" }
""",
    "root/app/build.rs": """fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-env=BUILT_FOR={}", std::env::var("TARGET").unwrap());
}
""",
    "root/app/src/main.rs": """fn main() {
    println!("app for {}: {}", env!("BUILT_FOR"), words::count("a b a"));
}
""",
    "root/words/Cargo.toml": """[package]
name = "words"
version = "0.1.0"
edition = "2021"
""",
    "root/words/src/lib.rs": """pub fn count(s: &str) -> usize {
    s.split(' ').count()
}

#[test]
fn counts() {
    assert_eq!(count("a b"), 2);
}
""",
    # fcntl's locks, which cargo's SQLite needs
    "root/locks.c": r"""#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>

static int lock(int fd, int cmd, int type, long at, long len, struct flock *f) {
    *f = (struct flock){ .l_type = type, .l_whence = SEEK_SET, .l_start = at, .l_len = len };
    return fcntl(fd, cmd, f) ? errno : 0;
}

/* what a child sees: errno of a non-blocking write lock on [at, at + 10) */
static int child(long at) {
    int st, pid = fork();
    if (!pid) {
        struct flock f;
        _exit(lock(open("locks.db", O_RDWR), F_SETLK, F_WRLCK, at, 10, &f));
    }
    waitpid(pid, &st, 0);
    return WEXITSTATUS(st);
}

int main(void) {
    struct flock f;
    int st, me = getpid(), fd = open("locks.db", O_RDWR | O_CREAT, 0644);
    int ok = !lock(fd, F_SETLK, F_WRLCK, 0x40000000, 10, &f);
    ok &= child(0x40000000) == EAGAIN && child(0x40000000 + 10) == 0;
    int pid = fork();
    if (!pid) {
        /* who holds it, then wait for it */
        int c = open("locks.db", O_RDWR);
        int r = lock(c, F_GETLK, F_WRLCK, 0, 0, &f) || f.l_type != F_WRLCK || f.l_pid != me ||
                f.l_start != 0x40000000 || f.l_len != 10;
        _exit(r || lock(c, F_SETLKW, F_WRLCK, 0x40000000, 10, &f));
    }
    usleep(200000);
    ok &= waitpid(pid, &st, WNOHANG) == 0;
    close(open("locks.db", O_RDONLY)); /* drops the process's locks (POSIX) */
    ok &= waitpid(pid, &st, 0) == pid && st == 0;
    ok &= child(0x40000000) == 0;
    printf("locks %s\n", ok ? "work" : "FAIL");
    return !ok;
}
""",
}
SCRIPT = """#!/bin/sh
export HOME=/root CARGO_TERM_COLOR=never
step() { "$@" > /tmp/out 2>&1; r=$?; cat /tmp/out; }
cd /root
step gcc -o locks locks.c
step ./locks
[ $r = 0 ] && echo "step: lo""cks ok"
cd app
step cargo --version --verbose
[ $r = 0 ] && echo "step: ver""sion ok"
step cargo build
[ $r = 0 ] && echo "step: bu""ild ok"
step cargo run --release
grep -q '^app for x86_64-unknown-prismos: 3' /tmp/out && echo "step: r""un ok"
step cargo build
[ $r = 0 ] && ! grep -q Compiling /tmp/out && echo "step: fr""esh ok"
cd ../words
step cargo test
grep -q 'test result: ok. 1 passed' /tmp/out && echo "step: te""st ok"
if [ -n "@ONLINE@" ]; then
    cd /root
    step cargo new net
    cd net
    echo 'itoa = "1"' >> Cargo.toml
    echo 'fn main() { println!("net {}", itoa::Buffer::new().format(42)); }' > src/main.rs
    step cargo run
    grep -q '^net 42' /tmp/out && echo "step: cra""tes.io ok"
fi
grep -E 'MemFree|OomKills' /proc/meminfo
echo "cargo: the"" end"
"""


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    online = os.environ.get("ONLINE", "")
    steps = ["locks", "version", "build", "run", "fresh", "test"] + (["crates.io"] if online else [])
    more = ["-netdev", "user,id=net0",
            "-device", "virtio-net-pci,netdev=net0,disable-modern=on"] if online else []
    text, missing = run(sys.argv, "cargo", SCRIPT.replace("@ONLINE@", online), FILES,
                        "cargo: the end", more)
    bad = [s for s in steps if "step: %s ok" % s not in text]
    if "disk I/O error" in text:
        bad.append("SQLite")
    if missing or bad:
        print("\nFAIL: cargo: " + ", ".join(bad or missing))
        sys.exit(1)
    print("\ncargo: %d of %d steps passed on PrismOS" % (len(steps), len(steps)))


if __name__ == "__main__":
    main()
