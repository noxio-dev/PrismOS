#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# patch_std.py <rust source tree> -- teach Rust's standard library PrismOS.
#
# std picks its code per system with long cfg lists that do not know
# `prismos`.  Each edit below names the text it expects: if a new Rust version
# moved it, the script stops instead of silently doing nothing.  Edits already
# in place are skipped, so it can run again on a patched tree, and files are
# only written when they change (cargo rebuilds what is newer).
import sys

LIB = sys.argv[1] + "/library/"
STD = LIB + "std/src/"
files = {}


def sub(path, old, new, count=1, was=()):
    """Replace `count` x `old` by `new`.  `was`: what older versions of this
    port had put there."""
    if path not in files:
        with open(path) as f:
            files[path] = [f.read()] * 2
    s = files[path][1]
    for text in (new,) + tuple(was):
        if s.count(text) == count:
            files[path][1] = s.replace(text, new)
            return
    if s.count(old) != count:
        sys.exit("ports/rustc: %s: expected %d x %r, found %d" % (path, count, old, s.count(old)))
    files[path][1] = s.replace(old, new)


def add_os(path, before, after, count=1):
    """Add prismos to the cfg lists that read `before` + `after`."""
    pad = before[:len(before) - len(before.lstrip(" "))]
    sub(path, before + after, before + pad + 'target_os = "prismos",\n' + after, count)


# std::os::unix::platform: std::os::redox is unix-flavoured MetadataExt over
# libc::stat, which is all PrismOS needs until it grows a module of its own.
sub(STD + "os/mod.rs",
    '#[cfg(target_os = "redox")]\npub mod redox;',
    '#[cfg(any(target_os = "redox", target_os = "prismos"))]\npub mod redox;')
sub(STD + "os/unix/mod.rs",
    '    #[cfg(target_os = "redox")]\n    pub use crate::os::redox::*;',
    '    #[cfg(any(target_os = "redox", target_os = "prismos"))]\n    pub use crate::os::redox::*;')

# std::env::consts::OS and friends (they were empty strings).
REDOX_CONSTS = '''#[cfg(target_os = "redox")]
pub mod os {
    pub const FAMILY: &str = "unix";
    pub const OS: &str = "redox";
    pub const DLL_PREFIX: &str = "lib";
    pub const DLL_SUFFIX: &str = ".so";
    pub const DLL_EXTENSION: &str = "so";
    pub const EXE_SUFFIX: &str = "";
    pub const EXE_EXTENSION: &str = "";
}
'''
sub(STD + "sys/env_consts.rs", REDOX_CONSTS,
    REDOX_CONSTS.replace("redox", "prismos") + "\n" + REDOX_CONSTS)

# argc/argv: mlibc passes them to .init_array functions, like glibc.
add_os(STD + "sys/args/unix.rs", '    target_os = "redox",\n', "")

# Random bytes: /dev/urandom.
sub(STD + "sys/random/mod.rs",
    'any(target_os = "aix", target_os = "hurd", target_os = "nto", target_os = "qnx") =>',
    'any(target_os = "aix", target_os = "hurd", target_os = "nto", target_os = "qnx", target_os = "prismos") =>')

# Threads have no name in the kernel (mlibc accepts one and drops it).
add_os(STD + "sys/thread/mod.rs", '            target_os = "redox",\n', "", count=2)
# available_parallelism(): sysconf(_SC_NPROCESSORS_ONLN).
add_os(STD + "sys/thread/unix.rs", '            target_os = "redox",\n',
       '            target_os = "wasi",\n        ) => {')

# Without this std is built as `restricted_std`, unusable by stable crates.
sub(LIB + "std/build.rs",
    '        || target_os == "redox"\n',
    '        || target_os == "redox"\n        || target_os == "prismos"\n')

# mlibc spells it __errno_location.
sub(STD + "sys/io/error/unix.rs",
    '            target_os = "teeos",\n        ),\n        link_name = "__errno_location"',
    '            target_os = "teeos",\n            target_os = "prismos",\n        ),\n'
    '        link_name = "__errno_location"')

# Close-on-exec: the kernel knows fcntl(F_SETFD) and has no FIOCLEX ioctl,
# std's default.  Everything std opens in two steps failed on it.
add_os(STD + "sys/fd/unix.rs", '        target_os = "redox",\n',
       '        target_os = "vxworks",\n', count=2)
# ... and the calls that set it at once.
sub(STD + "sys/pipe/unix.rs",
    '            target_os = "redox"\n        ) => unsafe {',
    '            target_os = "redox",\n            target_os = "prismos",\n        ) => unsafe {')
SOCK = STD + "sys/net/connection/socket/unix.rs"
add_os(SOCK, '                target_os = "cygwin",\n',
       '                target_os = "nto",\n                target_os = "qnx",\n'
       '                target_os = "solaris",\n            ) => {')
add_os(SOCK, '                    target_os = "cygwin",\n',
       '                    target_os = "nto",\n                    target_os = "qnx",\n'
       '                ) => {')
add_os(SOCK, '                target_os = "cygwin",\n', '            ) => unsafe {')

# Writing to a closed socket is an error, not a SIGPIPE.
for path in ("sys/net/connection/socket/mod.rs", "os/unix/net/stream.rs"):
    add_os(STD + path, '        target_os = "cygwin",\n',
           '    ) => {\n        use libc::MSG_NOSIGNAL;')

# File::lock() and the others: flock().
add_os(STD + "sys/fs/unix.rs", '                target_os = "redox",\n',
       '                target_vendor = "apple",\n            ) => {', count=5)

# current_exe(): /proc/self/exe.
L4RE = '#[cfg(target_os = "l4re")]\npub fn current_exe()'
sub(STD + "sys/paths/unix.rs", L4RE,
    '#[cfg(target_os = "prismos")]\npub fn current_exe() -> io::Result<PathBuf> {\n'
    '    crate::fs::read_link("/proc/self/exe")\n}\n\n' + L4RE,
    was=['#[cfg(any(target_os = "l4re", target_os = "prismos"))]\npub fn current_exe()'])

# Command::groups(): PrismOS has setgroups().  Older versions of this port
# switched it off; put the original line back.
KEEP = '#[cfg(not(target_os = "redox"))]'
sub(STD + "sys/process/unix/unix.rs", KEEP, KEEP, count=2,
    was=['#[cfg(not(any(target_os = "redox", target_os = "prismos")))]'])

# Unwinding: the toolchain's static libgcc_eh.
GCC_EH = ('#[cfg(target_os = "redox")]\n#[link(name = "gcc_eh", kind = "static", modifiers = "-bundle", '
          'cfg(target_feature = "crt-static"))]\n#[link(name = "gcc_s", cfg(not(target_feature = '
          '"crt-static")))]\nunsafe extern "C" {}\n')
sub(LIB + "unwind/src/lib.rs", GCC_EH,
    GCC_EH + '\n#[cfg(target_os = "prismos")]\n#[link(name = "gcc_eh", kind = "static", '
    'modifiers = "-bundle")]\nunsafe extern "C" {}\n')

changed = 0
for path, (before, after) in files.items():
    if after != before:
        with open(path, "w") as f:
            f.write(after)
        changed += 1
print("[rustc/patch] std: %d of %d files changed" % (changed, len(files)))
