#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
The dev image's rustc, under QEMU with the kernel of build/kernel: it compiles a
Rust program and runs it, then procedural macros, which it loads.  (sh usr/ports/rustc/build.sh stage rustc, make dev.)

    tests/rustc_test.py build/prismos-dev.img [qemu]
"""
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from boot_test import run_vm                         # noqa: E402
from dev_test import SHELL_PROMPT, verbose_variant   # noqa: E402
from qemu_common import kvm_flags                    # noqa: E402

HELLO = """use std::collections::BTreeMap;

fn main() {
    let mut m = BTreeMap::new();
    for w in "le noyau le compilateur le noyau".split(' ') {
        *m.entry(w).or_insert(0) += 1;
    }
    let caught = std::panic::catch_unwind(|| panic!("on purpose")).is_err();
    let sum: u64 = std::thread::spawn(|| (1..=1000u64).sum()).join().unwrap();
    println!("compiled by rustc on PrismOS: {m:?} {sum} {caught}");
}
"""
OUTPUT = ('compiled by rustc on PrismOS: {"compilateur": 1, "le": 3, "noyau": 2} '
          '500500 true')
MACROS = """extern crate proc_macro;
use proc_macro::TokenStream;

#[proc_macro]
pub fn answer(_: TokenStream) -> TokenStream {
    "fn answer() -> u32 { 42 }".parse().unwrap()
}

#[proc_macro_derive(Name)]
pub fn name(item: TokenStream) -> TokenStream {
    let n = item.into_iter().skip_while(|t| t.to_string() != "struct").nth(1).expect("a struct").to_string();
    format!("impl {n} {{ fn name() -> &'static str {{ \\"{n}\\" }} }}").parse().unwrap()
}

#[proc_macro]
pub fn broken(_: TokenStream) -> TokenStream {
    panic!("the macro gives up")
}
"""
USER = """#[derive(shout::Name)]
struct Penguin;
shout::answer!();
fn main() {
    println!("made by macros on PrismOS: {} {}", Penguin::name(), answer());
}
"""
# Written to a script: the expected words must not be in what is typed.
SCRIPT = """#!/bin/sh
cd /root 2>/dev/null || cd /
time rustc --version --verbose
rustc --print sysroot
time rustc hello.rs && ./hello
time rustc -O -o hello2 hello.rs && ./hello2
time rustc --crate-type proc-macro shout.rs && rustc --extern shout=libshout.so user.rs && ./user
echo 'shout::broken!(); fn main() {}' > broken.rs
rustc --extern shout=libshout.so broken.rs; echo "broken macro: exit $?"
grep -E 'MemFree|SwapFree|OomKills' /proc/meminfo
echo "rustc: the end"
"""


def prepare(argv, tool, script, files):
    """The dev image of argv[1] with `files` and `script` added."""
    build = os.path.dirname(os.path.abspath(argv[1]))
    if not os.path.exists(os.path.join(build, "root-dev", "usr", "bin", tool)):
        sys.exit("no %s in the dev image (build.sh stage %s, then make dev)" % (tool, tool))
    with open(os.path.join(build, "kernel"), "rb") as f:
        files = {**files, "usr/bin/rustcrun": script, "boot/kernel/kernel": f.read()}
    return verbose_variant(build, int(os.environ.get("DEV_ROOT_SIZE", "2048")), files)


def run(argv, tool, script, files, end, more=(), steps=()):
    """Boot prepare()'s image, run the script until it prints `end`; return the
    text and what was missing.  With `steps` (run_vm's, after the first) the
    guest may reboot."""
    return boot(argv, prepare(argv, tool, script, files), end, more, steps)


def boot(argv, image, end, more=(), steps=()):
    qemu = argv[2] if len(argv) > 2 else "qemu-system-x86_64"
    cmd = [qemu] + kvm_flags() + [
        "-snapshot", "-m", os.environ.get("TEST_MEM", "2048M"), "-smp", "2",
        "-display", "none", *([] if steps else ["-no-reboot"]),
        "-chardev", "stdio,id=ser,signal=off", "-serial", "chardev:ser",
        "-device", "ahci,id=ahci0",
        "-drive", "id=boot,file=%s,format=raw,if=none" % image,
        "-device", "ide-hd,drive=boot,bus=ahci0.0", *more]
    return run_vm(cmd, [(SHELL_PROMPT, "rustcrun\r", 1), *steps], [end],
                  int(os.environ.get("TEST_TIMEOUT", "150")), autologin=True)


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    text, missing = run(sys.argv, "rustc", SCRIPT, {"root/hello.rs": HELLO, "root/shout.rs": MACROS, "root/user.rs": USER}, "rustc: the end")
    n = text.count(OUTPUT)
    if missing or n != 2:
        print("\nFAIL: rustc, %d of 2 programs" % n)
        sys.exit(1)
    if "made by macros on PrismOS: Penguin 42" not in text:
        sys.exit("\nFAIL: rustc, procedural macros")
    if "the macro gives up" not in text or "broken macro: exit 1" not in text:
        sys.exit("\nFAIL: rustc, a macro that panics")
    print("\nrustc: 2 of 2 programs compiled and run on PrismOS, and procedural macros")


if __name__ == "__main__":
    main()
