#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# Phase 4.3: teach libstdc++'s build the x86_64-prismos triplet.
#
# gcc's patch (ports/toolchain/patches/gcc-14.2.0-prismos.patch) is a context
# diff against files whose text is stable.  libstdc++-v3 is different: what
# decides its build is the GENERATED `configure` (libtool's expanded
# libtool.m4 and crossconfig.m4 live inside it, thousands of lines whose
# exact layout moves between releases), so the edits are made by anchored
# rewrites instead of a context patch -- and every anchor is asserted: a
# release whose text does not contain it stops the build with a message
# naming the anchor, never a silently half-patched tree.
#
# What a new OS has to answer, and what this script does about it:
#
#   1. libstdc++-v3/configure.host  -- `os_include_dir`.  prismos gets
#      os/generic: no glibc ctype tables, no <features.h>; the ISO C
#      functions of mlibc are all it needs (the same answer the other
#      mlibc systems' ports gave: the gnu-linux directory assumes glibc's
#      private ctype / locale symbols).
#   2. libstdc++-v3/configure       -- crossconfig.m4's host switch
#      (`*-linux* | *-uclinux* | *-gnu* | ...`): an unknown host falls to
#      AC_MSG_ERROR "No support for this host/target combination".  prismos
#      takes the GNU/Linux branch: the same compile and link probes, the
#      same HAVE_* answers a Linux-shaped libc gives.
#   3. libstdc++-v3/configure       -- libtool.  An unknown host_os gets
#      dynamic_linker=no, which turns can_build_shared off: no
#      libstdc++.so, only the archive.  Every `case $host_os` label that
#      names linux* also names prismos* afterwards (deplibs check, the
#      version_type=linux / soname spec, the GNU ld archive commands, the
#      C++ tag's shared-library support).
#
#   4. gcc/configure              -- libtool again, for a compiler that runs on
#      PrismOS (ports/gcc-native): with can_build_shared off the driver is
#      built without ENABLE_SHARED_LIBGCC, links no -lgcc_s, and the
#      libstdc++.so.6 it makes does not name libgcc_s.so.1.
#
# Idempotent (a label that already names prismos* is left alone) and
# exit status 0 only when every anchor was found.
#
# Usage:  prep.py <gcc-source-dir>
#         prep.py --selftest

import os
import re
import sys
import tempfile

OS = "prismos"


def die(msg):
    sys.stderr.write("ports/libstdcxx/prep.py: %s\n" % msg)
    sys.exit(1)


def read(path):
    try:
        with open(path, encoding="utf-8", errors="surrogateescape") as f:
            return f.read()
    except OSError as e:
        die("%s: %s" % (path, e))


def write(path, text):
    with open(path, "w", encoding="utf-8", errors="surrogateescape") as f:
        f.write(text)


# ---- 1. configure.host ---------------------------------------------------------

# The OS table's GNU/Linux entry: `gnu* | linux* | kfreebsd*-gnu | ...)`.
HOST_ANCHOR = re.compile(
    r"^(?P<ind>[ \t]*)gnu\*[ \t]*\|[ \t]*linux\*[^\n]*\)[ \t]*$", re.M)


def prep_configure_host(text):
    if re.search(r"^[ \t]*%s\*\)" % OS, text, re.M):
        return text, "already"
    m = HOST_ANCHOR.search(text)
    if not m:
        die("configure.host: no `gnu* | linux* | ...)` entry in the "
            "host_os table (the anchor the prismos entry goes before)")
    ind = m.group("ind")
    entry = (
        "%s%s*)\n"
        "%s  # Phase 4.3: mlibc, no glibc internals -- the generic OS\n"
        "%s  # directory (ctype masks, os_defines.h) needs only ISO C.\n"
        "%s  os_include_dir=\"os/generic\"\n"
        "%s  ;;\n" % (ind, OS, ind, ind, ind, ind))
    return text[:m.start()] + entry + text[m.start():], "added"


# ---- 2. + 3. configure -----------------------------------------------------------

# crossconfig.m4's host switch, as it stands expanded in `configure`.
CROSS_ANCHOR = re.compile(
    r"^(?P<ind>[ \t]*)\*-linux\*[ \t]*\|[ \t]*\*-uclinux\*[ \t]*\|"
    r"[ \t]*\*-gnu\*", re.M)


def prep_crossconfig(text):
    if re.search(r"\*-linux\*[ \t]*\|[ \t]*\*-%s\*" % OS, text):
        return text, 0, "already"
    n = len(CROSS_ANCHOR.findall(text))
    if n < 1:
        die("configure: crossconfig's `*-linux* | *-uclinux* | *-gnu* ...` "
            "host case not found (the anchor the prismos host goes into)")
    text = CROSS_ANCHOR.sub(
        lambda m: "%s*-linux* | *-%s* | *-uclinux* | *-gnu*" % (m.group("ind"), OS),
        text)
    return text, n, "added"


# A `case` label line: `   linux* | k*bsd*-gnu | gnu*)` (alone or followed by
# a command on the same line).  No quote, `$`, backquote or `=` in the
# label part: that is how a label is told from an assignment or a string.
LABEL = re.compile(
    r"^(?P<ind>[ \t]*)(?P<labels>[^\s=()#'\"$`;&][^=()'\"$`;&]*?)\)(?P<rest>[ \t]*(?:[^\n]*))$")
# a bare `linux*` token: not `*linux*`, not `uclinux*`, not `-linux*`, and not
# `linux*oldld*`, libtool's label for a Linux without shared libraries: a bare
# `linux*` put there turns them off on every Linux host
TOKEN = re.compile(r"(?<![\w*\-])linux\*(?![\w*])")


def prep_libtool(text):
    out = []
    n = 0
    for line in text.split("\n"):
        m = LABEL.match(line)
        if m and TOKEN.search(m.group("labels")) \
                and not re.search(r"(?<![\w*\-])%s\*" % OS, m.group("labels")):
            labels = TOKEN.sub("linux* | %s*" % OS, m.group("labels"), count=1)
            line = "%s%s)%s" % (m.group("ind"), labels, m.group("rest"))
            n += 1
        out.append(line)
    return "\n".join(out), n


def prep_configure(text):
    text, ncross, how = prep_crossconfig(text)
    text, nlibtool = prep_libtool(text)
    if how != "already" and nlibtool < 1:
        die("configure: no `case $host_os` label naming linux* (libtool's "
            "dynamic_linker / deplibs blocks) -- the generated libtool "
            "text moved, the anchor needs updating")
    return text, ncross, nlibtool, how


def main_tree(src):
    v3 = os.path.join(src, "libstdc++-v3")
    if not os.path.isdir(v3):
        die("%s: no libstdc++-v3 (is this the gcc source tree?)" % src)
    path = os.path.join(v3, "configure.host")
    text, how = prep_configure_host(read(path))
    if how != "already":
        write(path, text)
    print("[libstdcxx/prep] configure.host: os_include_dir os/generic (%s)" % how)
    path = os.path.join(v3, "configure")
    text, ncross, nlibtool, how = prep_configure(read(path))
    if how != "already" or nlibtool:
        write(path, text)
    print("[libstdcxx/prep] configure: host case %s (%d), libtool labels +%d"
          % (how, ncross, nlibtool))
    path = os.path.join(src, "gcc", "configure")
    if os.path.exists(path):
        text, n = prep_libtool(read(path))
        if n:
            write(path, text)
        elif not re.search(r"linux\* \| %s\*" % OS, text):
            die("gcc/configure: no `case $host_os` label naming linux*")
        print("[libstdcxx/prep] gcc/configure: libtool labels +%d" % n)


# ---- self test: the anchors against fixtures shaped like the real text ---------

CONFIGURE_HOST = """\
# Set any OS-dependent and CPU-independent bits.
# THIS TABLE IS SORTED.  KEEP IT THAT WAY.
case "${host_os}" in
  aix*)
    os_include_dir="os/aix"
    ;;
  darwin*)
    os_include_dir="os/bsd/darwin"
    ;;
  gnu* | linux* | kfreebsd*-gnu | knetbsd*-gnu)
    os_include_dir="os/gnu-linux"
    ;;
  *)
    os_include_dir="os/generic"
    ;;
esac
"""

CONFIGURE = """\
case "${host}" in
  *-darwin*)
    :
    ;;
  *-linux* | *-uclinux* | *-gnu* | *-kfreebsd*-gnu | *-cygwin*)
    GLIBCXX_CHECK_COMPILER_FEATURES=1
    ;;
  *)
    as_fn_error $? "No support for this host/target combination." "$LINENO" 5
   ;;
esac
case $host_os in
linux* | k*bsd*-gnu | kopensolaris*-gnu | gnu*)
  lt_cv_deplibs_check_method=pass_all
  ;;
esac
# No shared lib support for Linux oldld, aout, or coff.
linux*oldld* | linux*aout* | linux*coff*)
  dynamic_linker=no
  ;;
# This must be glibc/ELF.
linux* | k*bsd*-gnu | kopensolaris*-gnu | gnu*)
  version_type=linux # correct to gnu/linux during the next big refactor
  dynamic_linker='GNU/Linux ld.so'
  ;;
      gnu* | linux* | tpf* | uclinux* | uclinuxfdpiceabi* | k*bsd*-gnu | kopensolaris*-gnu)
        archive_cmds='$CC -shared'
        ;;
  *linux*) not_a_label=1 ;;
  uclinux*) neither=1 ;;
    case $lt_cv_nm in *linux*) x=1;; esac
    echo "linux* | x)"
lt_prog_compiler_wl='-Wl,'; linux*) ;;
    linux*) lt_x=1 ;;
"""


def selftest():
    fails = []

    def expect(ok, what):
        print("prep.py selftest: %s %s" % ("ok  " if ok else "FAIL", what))
        if not ok:
            fails.append(what)

    h, how = prep_configure_host(CONFIGURE_HOST)
    expect(how == "added" and 'prismos*)\n    # Phase' in h
           and h.index("prismos*)") < h.index("gnu* | linux*"),
           "configure.host: the prismos entry lands before the GNU/Linux one")
    expect(prep_configure_host(h)[1] == "already", "configure.host: idempotent")
    expect('os_include_dir="os/generic"' in h.split("prismos*)")[1].split(";;")[0],
           "configure.host: prismos gets os/generic")

    c, ncross, nlt, how = prep_configure(CONFIGURE)
    expect(ncross == 1, "crossconfig host case: one anchor, rewritten")
    expect("*-linux* | *-prismos* | *-uclinux* | *-gnu* | *-kfreebsd*-gnu | *-cygwin*)" in c,
           "crossconfig host case: the rest of the label list is untouched")
    expect("linux* | prismos* | k*bsd*-gnu | kopensolaris*-gnu | gnu*)" in c
           and c.count("linux* | prismos* | k*bsd*-gnu | kopensolaris*-gnu | gnu*)") == 2,
           "libtool: both `linux* | k*bsd*-gnu ...` blocks (deplibs, dynamic_linker)")
    expect("gnu* | linux* | prismos* | tpf* | uclinux* | uclinuxfdpiceabi* | k*bsd*-gnu"
           in c, "libtool: the GNU ld archive_cmds label")
    expect("*linux*) not_a_label=1" in c and "prismos" not in
           [l for l in c.split("\n") if "not_a_label" in l][0],
           "a `*linux*` pattern is not a label of ours")
    expect("\nlinux*oldld* | linux*aout* | linux*coff*)\n" in c,
           "libtool: the label of a Linux without shared libraries is left alone")
    expect("uclinux*) neither=1" in c, "a bare `uclinux*` is left alone")
    expect('case $lt_cv_nm in *linux*) x=1;; esac' in c
           and 'echo "linux* | x)"' in c, "strings and nested patterns are left alone")
    expect(nlt == 4, "libtool: exactly the four label lines (got %d)" % nlt)
    c2, ncross2, nlt2, how2 = prep_configure(c)
    expect(c2 == c and nlt2 == 0 and how2 == "already", "configure: idempotent")

    # a tree without the anchors must stop, not half-patch
    for what, fn, arg in (("host table", prep_configure_host, "case x in\n  *) ;;\nesac\n"),
                          ("crossconfig", prep_configure, "case $host_os in\nlinux*) ;;\nesac\n")):
        try:
            fn(arg)
            expect(False, "missing %s anchor stops the build" % what)
        except SystemExit:
            expect(True, "missing %s anchor stops the build" % what)

    # the whole tree entry point, on a scratch tree
    with tempfile.TemporaryDirectory() as d:
        v3 = os.path.join(d, "libstdc++-v3")
        os.makedirs(v3)
        write(os.path.join(v3, "configure.host"), CONFIGURE_HOST)
        write(os.path.join(v3, "configure"), CONFIGURE)
        main_tree(d)
        main_tree(d)  # twice: idempotent end to end
        expect("prismos" in read(os.path.join(v3, "configure.host"))
               and read(os.path.join(v3, "configure")).count("prismos") >= 5,
               "main_tree: both files patched, twice without harm")

    if fails:
        sys.stderr.write("prep.py selftest: %d check(s) failed\n" % len(fails))
        sys.exit(1)
    print("prep.py selftest: all checks passed")


if __name__ == "__main__":
    if len(sys.argv) == 2 and sys.argv[1] == "--selftest":
        selftest()
    elif len(sys.argv) == 2:
        main_tree(sys.argv[1])
    else:
        sys.stderr.write(__doc__ if __doc__ else "usage: prep.py <gcc-src> | --selftest\n")
        sys.stderr.write("usage: prep.py <gcc-source-dir> | --selftest\n")
        sys.exit(2)
