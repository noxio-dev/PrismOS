#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
The source tree of the rustc that runs on PrismOS: a copy of the compiler,
apart from the one the host's rustc is built from, with

  * the driver as an ordinary library: PrismOS programs are static, the whole
    compiler is one executable;
  * the sysroot found from the executable's path (dladdr knows nothing in a
    static program);
  * the few crates that list the systems they know, taught PrismOS.

    patch_rustc.py <rustc source> <libc crate> <port> <output>

Every edit is checked; files are only written when they change.
"""
import os
import shutil
import sys

SRC, LIBC, PORT, OUT = (os.path.abspath(a) for a in sys.argv[1:5])
VENDOR = os.path.join(SRC, "vendor")


def put(path, data):
    if isinstance(data, str):
        data = data.encode()
    try:
        with open(path, "rb") as f:
            if f.read() == data:
                return
    except FileNotFoundError:
        os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as f:
        f.write(data)


def edits(path, subs):
    with open(path, "rb") as f:
        data = f.read()
    if not subs:
        return data
    text = data.decode()
    for old, new, *times in subs:       # `times`: that many places, all changed
        n = times[0] if times else 1
        if text.count(old) < 1 or times and text.count(old) != n:
            sys.exit("ports/rustc: anchor not found in %s: %r" % (path, old[:70]))
        text = text.replace(old, new, n)
    return text


def tree(src, dst, changes, skip=()):
    """Copy `src` over `dst` with `changes` ({relative path: edits})."""
    left = dict(changes)
    for base, dirs, files in os.walk(src):
        rel = os.path.relpath(base, src)
        dirs[:] = [d for d in dirs if os.path.normpath(os.path.join(rel, d)) not in skip]
        for f in files:
            name = os.path.normpath(os.path.join(rel, f))
            put(os.path.join(dst, name), edits(os.path.join(base, f), left.pop(name, None)))
    if left:
        sys.exit("ports/rustc: not in %s: %s" % (src, ", ".join(left)))


tree(os.path.join(SRC, "compiler"), os.path.join(OUT, "compiler"), {
    "rustc_driver/Cargo.toml": [('crate-type = ["dylib"]', 'crate-type = ["rlib"]')],
    # start files, libc: the port's rust-ld
    "rustc_codegen_ssa/src/back/link.rs": [(
        "                    LinkerFlavor::Gnu(..) | LinkerFlavor::Darwin(..) | LinkerFlavor::Unix(..) => {\n"
        "                        \"ld\"\n",
        "                    LinkerFlavor::Gnu(..) | LinkerFlavor::Darwin(..) | LinkerFlavor::Unix(..) => {\n"
        "                        if cfg!(target_os = \"prismos\") { \"rust-ld\" } else { \"ld\" }\n")],
    "rustc_session/src/filesearch.rs": [(
        "    use std::ffi::{CStr, OsStr};\n"
        "    use std::os::unix::prelude::*;\n",
        "    // A static program: the \"library\" is the executable, in bin/, one\n"
        "    // level below the sysroot like lib/.\n"
        "    if cfg!(target_os = \"prismos\") {\n"
        "        let _ = function;\n"
        "        let exe = std::env::current_exe().map_err(|e| e.to_string())?;\n"
        "        return try_canonicalize(exe).map_err(|e| e.to_string());\n"
        "    }\n\n"
        "    use std::ffi::{CStr, OsStr};\n"
        "    use std::os::unix::prelude::*;\n")],
}, skip=("rustc_codegen_gcc", "rustc_codegen_cranelift"))

# rustc_proc_macro is this library's source, built as a part of the compiler
tree(os.path.join(SRC, "library/proc_macro"), os.path.join(OUT, "library/proc_macro"), {})
# rustc_attr_ir's documentation includes these
EXAMPLES = "tests/ui/attributes/doc_examples"
tree(os.path.join(SRC, EXAMPLES), os.path.join(OUT, EXAMPLES), {})

CRATES = {
    "errno-0.3.14": {"src/unix.rs": None},
    "getrandom-0.3.3": {
        "src/backends.rs": [
            ('        target_os = "hurd",\n', '        target_os = "hurd",\n        target_os = "prismos",\n')],
        "src/util_libc.rs": [('target_os = "hurd", ', 'target_os = "hurd", target_os = "prismos", ')],
        "Cargo.toml": [('target_os = "hurd", ', 'target_os = "hurd", target_os = "prismos", ')]},
    # RTLD_LAZY, NOW, GLOBAL and LOCAL: mlibc's values are the Hurd's
    "libloading-0.9.0": {"src/os/unix/consts.rs": [
        ('            target_os = "hurd",\n', '            target_os = "hurd",\n            target_os = "prismos",\n', 4)]},
    # rustix for two calls std has too
    "tempfile-3.23.0": {
        "src/file/imp/unix.rs": [("    rustix::fs::{rename, unlink},\n    std::fs::hard_link,",
                                  "    std::fs::{hard_link, remove_file as unlink, rename},")],
        "Cargo.toml": [("[target.'cfg(any(unix, target_os = \"wasi\"))'.dependencies.rustix]",
                        "[target.'cfg(target_os = \"linux\")'.dependencies.rustix]")]},
}


def errno_edit(path):
    with open(path) as f:
        text = f.read()
    i = text.index('link_name = "__errno_location"')
    j = text.rindex('target_os = "linux"', 0, i)
    return [(text[j - 60:i], text[j - 60:j] + 'target_os = "prismos",\n            ' + text[j:i])]


CRATES["errno-0.3.14"]["src/unix.rs"] = errno_edit(os.path.join(VENDOR, "errno-0.3.14/src/unix.rs"))

patches = {"libc": LIBC, "ctrlc": os.path.join(PORT, "crates", "ctrlc")}
for crate, changes in CRATES.items():
    path = os.path.join(OUT, "crates", crate)
    tree(os.path.join(VENDOR, crate), path, changes)
    patches[crate.rsplit("-", 1)[0]] = path

put(os.path.join(OUT, "Cargo.toml"),
    "# generated by usr/ports/rustc/patch_rustc.py -- do not edit\n"
    "[workspace]\nresolver = \"2\"\nmembers = [\"compiler/rustc\"]\nexclude = [\"crates\", \"library\"]\n\n"
    "[patch.crates-io]\n" + "".join('%s = { path = "%s" }\n' % p for p in sorted(patches.items())))
put(os.path.join(OUT, ".cargo", "config.toml"),
    "# generated by usr/ports/rustc/patch_rustc.py -- do not edit\n"
    "[source.crates-io]\nreplace-with = \"vendored-sources\"\n\n"
    "[source.\"git+https://github.com/rust-lang/team\"]\n"
    "git = \"https://github.com/rust-lang/team\"\nreplace-with = \"vendored-sources\"\n\n"
    "[source.vendored-sources]\ndirectory = \"%s\"\n" % VENDOR)
# Cargo takes the patched crates into the lock file by itself.
if not os.path.exists(os.path.join(OUT, "Cargo.lock")):
    shutil.copy(os.path.join(SRC, "Cargo.lock"), OUT)
