#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
"""
What is compiled as .prkg packages, in a directory with its index.

    tools/mkprkgs.py [-o build/prkgs] [--release 1] [name...]
    tools/mkprkgs.py --from build/selfbase        what PrismOS itself compiled

Without names: every package that is built.  The graphical libraries, the C
library and the kernel are packages with --from build/selfbase only: there,
each part of tests/base_on_prismos_test.py left its own tree.

A file is in one package: the first of the list that has it.  A package brings
the links that the image has to its files (BusyBox's commands), and depends on
those with the shared libraries it names, but not on what the normal image
(build/root) already has.
"""
import argparse
import concurrent.futures
import os
import re
import shutil
import subprocess
import sys
import tempfile

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PORTS = "usr/ports/%s/build.sh"
KERNEL = "sys/kern/Cargo.toml", r'^version = "(\S+)"'
SYSROOT = "xorg-native/sysroot"
REST = ()


def var(port, name):                    # NAME_VER=${NAME_VER:-1.2}, or NAME_VER="1.2"
    return PORTS % port, r'^%s="?(?:\S*:-)?([\w.]+)' % name


def tar(port, name):                    # name-1.2.tar.xz, or NAME=name-1.2
    return PORTS % port, r"\b%s-(\d[\w.]*?)(?:\.t(?:ar|gz)|[\"\s]|$)" % name


def x(port, *version, about):           # a graphical program with a tree of its own
    return "xlibs", [(port + "-out", "")], (var if version else tar)(port, *(version or (port,))), about


GNU = "userland-out/gnu/"
# name: (part of tests/base_on_prismos_test.py, its trees or files [(in build/, where it goes)],
#        (file, pattern of the version), description)
# Of two files for one path, the first counts.
PACKAGES = {
    "prismos-programs": ("pkgs", [("pkg-root", "")], KERNEL, "PrismOS's own programs (usr/pkg)"),
    "busybox": ("busybox", [("busybox-out/busybox", "usr/bin/busybox")], var("busybox", "BUSYBOX_VER"),
                "BusyBox, and its commands"),
    "bash": ("shell", [("bash-out/bash", "usr/bin/bash")], var("bash", "BASH_VER"), "The GNU shell"),
    "make": ("shell", [("userland-out/make", "usr/bin/make")], var("userland", "MAKE_VER"), "GNU make"),
    "patch": ("shell", [(GNU + "patch", "usr/bin/patch")], var("userland", "PATCH_VER"), "GNU patch"),
    "pkg-config": ("shell", [("userland-out/pkg-config", "usr/bin/pkg-config")], var("userland", "PKGCONFIG_VER"),
                   "Finds the libraries that a program is built with"),
    "coreutils": ("coreutils", [(GNU + "coreutils", "usr/bin/coreutils")], var("userland", "COREUTILS_VER"),
                  "The GNU file, text and shell commands"),
    "diffutils": ("busybox", [(GNU + p, "usr/bin/" + p) for p in ("cmp", "diff", "diff3", "sdiff")],
                  var("userland", "DIFFUTILS_VER"), "GNU diff and cmp"),
    "findutils": ("busybox", [(GNU + p, "usr/bin/" + p) for p in ("find", "xargs")],
                  var("userland", "FINDUTILS_VER"), "GNU find and xargs"),
    "ncurses": ("terminal", [("ncurses-out/libncursesw.so.6", "usr/lib/libncursesw.so.6"), ("ncurses-out/usr", "usr"),
                             ("ncurses-out/tic", "usr/bin/tic"), ("ncurses-out/terminfo", "usr/share/terminfo"),
                             (SYSROOT, "")],
                var("ncurses", "NCURSES_VER"), "The library of full-screen terminal programs"),
    "nano": ("terminal", [("nano-out/nano", "usr/bin/nano")], var("nano", "NANO_VER"), "A text editor"),
    "htop": ("terminal", [("htop-out/htop", "usr/bin/htop")], var("htop", "HTOP_VER"), "A process viewer"),
    "btop": ("btop", [("btop-out/btop", "usr/bin/btop")], var("btop", "BTOP_VER"), "A resource monitor"),
    "python": ("python", [("cpython-out/python3", "usr/bin/python3"), ("cpython-out/usr", "usr")],
               var("cpython", "CPYTHON_VER"), "The Python language"),
    "openssl": ("network", [("openssl-out/sysroot", "")], var("openssl", "OPENSSL_VER"),
                "OpenSSL's static libraries and headers"),
    "curl": ("network", [("curl-out/root", "")], var("curl", "CURL_VER"), "Transfers over HTTPS, and the CA certificates"),
    "openssh": ("network", [("openssh-out", "usr")], ("usr/ports/openssh/build.sh", r"V_(\d+_\d+_P\d+)"),
                "The ssh client, server and tools"),
    "git": ("network", [("git-out/root", "")], tar("git", "git"), "The git version control system"),
    "meson": ("meson", [("meson-out", "")], tar("meson", "meson"), "Meson and Ninja, build systems"),
    "cmake": ("cmake", [("cmake-out", "")], tar("cmake", "cmake"), "CMake, a build system"),
    "devtools": ("devtools", [("devtools-out", "")], tar("devtools", "bison"),
                 "m4, bison, flex, msgfmt, Mako and an SVG converter (bison's version)"),
    "imgtools": ("imgtools", [("imgtools-out", "")], tar("imgtools", "e2fsprogs"),
                 "e2fsprogs, dosfstools, mtools and xorriso (e2fsprogs' version)"),
    "jdktools": ("openjdk", [("jdktools-out", "")], ("usr/ports/openjdk/tools.sh", r"autoconf-(\d[\d.]*)\.tar"),
                 "autoconf, zip and file, to build OpenJDK (autoconf's version)"),
    "openjdk17": ("openjdk", [("openjdk-out", "")], var("openjdk", "VERSION"), "Java 17: the whole JDK, with AWT and Swing"),
    "perl": ("perl", [("perl-out/root", "")], tar("perl", "perl"), "The Perl language"),
    "gcc": ("gcc", [("gcc-native-out", "")], var("gcc-native", "GCC_VER"), "The GNU C and C++ compilers"),
    "gcc-libs": ("gcc", [("gcc-runtime-out/usr/lib/libstdc++.so.6.0.33", "usr/lib/libstdc++.so.6"),
                         ("gcc-runtime-out", "")], var("gcc-native", "GCC_VER"),
                 "libstdc++ and libgcc, shared and static, and their headers"),
    "binutils": ("binutils", [("binutils-out", "usr/bin")], var("binutils", "BINUTILS_VER"),
                 "as, ld and the other GNU binary tools"),
    "rust": ("rust", [("rustc-prismos/dist", "")], var("rustc", "RUST_VER"), "rustc, cargo and std"),
    # to build rustc without building LLVM: copy it to build/llvm-prismos
    "llvm-rust": ("llvm", [("llvm-prismos/" + d, "usr/lib/llvm-rust/" + d) for d in ("bin", "lib", "include")],
                  var("rustc", "RUST_VER"), "LLVM's static libraries and headers, to build rustc (its version)"),
    "proofs": ("proofs", [("usr/bin-mlibc-dyn/hello", "usr/bin/hello-dyn"), ("usr/bin-mlibc-dyn/dltest", "usr/bin/dltest"),
                          ("usr/bin-mlibc-dyn/libdlplug.so", "usr/lib/libdlplug.so"), ("cxx-out/cxxtest", "usr/bin/cxxtest")],
               KERNEL, "Small programs that check the C and C++ libraries"),
    "libc": ("../selflibc", [("overlay", "")], ("usr/ports/mlibc/README.md", r"mlibc (\d+\.\d+\.\d+)"),
             "The C library (mlibc) and ld.so, shared and static"),
    # what an installer writes on the disk (tools/mkimage.py), and the menu
    "loader": ("../selfbuild", [(f, "usr/lib/prismos/boot/" + f) for f in (
        "boot0.bin", "boot0vbr.bin", "boot1.bin", "loader.bin", "loader.efi")]
        + [(os.path.join(REPO, f), "usr/lib/prismos/" + os.path.basename(f)) for f in (
            "tools/mkimage.py", "tools/mkiso.py", "sys/include/prism.inc")]
        + [(os.path.join(REPO, "sys/boot/lua"), "boot/lua"),
           (os.path.join(REPO, "sys/boot/conf/defaults-loader.conf"), "boot/defaults/loader.conf")], KERNEL,
               "The boot loader, its menu, and what makes a disk image"),
    "kernel": ("../selfbuild", [("kernel", "boot/kernel/kernel"), ("*.kmod", "usr/lib/modules/%s")], KERNEL,
               "The kernel and its modules"),
    "xkbcomp": ("xbase", [("xkbcomp-out/root", "")], var("xkbcomp", "XKBCOMP_VER"), "The keyboard layouts and their compiler"),
    "xkbtools": ("xbase", [("xkbtools-out", "")], tar("xkbtools", "setxkbmap"), "setxkbmap and xmodmap (setxkbmap's version)"),
    "xeyes": x("xeyes", about="Eyes that follow the mouse"),
    "feh": x("feh", "FEH_VER", about="An image viewer, which sets the wallpaper too"),
    "twm": x("twm", about="A small window manager"),
    "xterm": x("xterm", about="A terminal emulator"),
    "xdpyinfo": x("xdpyinfo", about="Describes an X display"),
    "xauth": x("xauth", about="Edits X's access keys"),
    "xinit": x("xinit", about="xinit and startx, which start X"),
    "xclip": x("xclip", "VERSION", about="The X clipboard for the command line"),
    "xsetroot": x("xsetroot", "XSETROOT_VER", about="Sets the background and the cursor of X"),
    "xclock": x("xclock", about="A clock"),
    "xcalc": x("xcalc", "XCALC_VER", about="A calculator"),
    "xserver": ("xserver", [("xserver-out/root", "")], var("xserver", "XSERVER_VER"), "The X server (Xorg)"),
    "glxgears": ("xserver", [("glxgears-out", "")], var("glxgears", "VER"), "The OpenGL gears"),
    # (the panel and the default programs as the image has them, for the programs of xfce-apps)
    "xfce": ("desktop", [("xfce-apps-out/root/" + f, f) for f in (
        "etc/xdg/xfce4/helpers.rc", "etc/xdg/xfce4/xfconf/xfce-perchannel-xml/xfce4-panel.xml")] + [("xfce-out/root", ""),
              (os.path.join(REPO, "usr/ports/xfwm4/root"), "")], ("usr/ports/xfwm4/build.sh", r"^XFWM=xfwm4-(\S+)"), "The XFCE desktop"),
    "xfce-apps": ("desktop", [("xfce-apps-out/root", "")], tar("xfce-apps", "thunar"),
                  "XFCE's file manager, terminal, editors and image viewer (Thunar's version)"),
    # the ports of a part share one sysroot: here what each part adds, with the headers
    "xorg-libs": ("xbase", [(SYSROOT, "")], var("xcore", "LIBX11_VER"),
                  "libX11, libxcb, FreeType, libdrm, pixman, libevdev (libX11's version)"),
    "xorg-libs-extra": ("xlibs", [(SYSROOT, "")], tar("xeyes", "libXt"),
                        "Xt, Xaw, Xpm, Xcursor, libpng, libjpeg and Imlib2 (Xt's version)"),
    "mesa": ("xserver", [(SYSROOT, "")], var("mesa", "MESA_VER"), "OpenGL (Mesa), and the X server's input driver"),
    "glib": ("gtk", [(SYSROOT, "")], var("glib", "GLIB_VER"), "GLib, D-Bus, fontconfig, HarfBuzz, cairo and Pango (GLib's version)"),
    "gtk3": ("desktop", [("gtk3-out/root", ""), (SYSROOT, "")] + [
        (os.path.join(REPO, "usr/ports/xterm/dejavu", f), to + f) for f, to in (    # for xterm, with these fonts
            ("fonts.dir", "usr/share/fonts/dejavu/"), ("20-fonts.conf", "usr/share/X11/xorg.conf.d/"))], (PORTS % "gtk3", r"^GTK=gtk\+-(\S+)"),
             "GTK 3, and the libraries of XFCE (GTK's version)"),
    # what the image has and no package above: text only, checked by rest()
    "libc-headers": ("..", REST, ("usr/ports/mlibc/README.md", r"mlibc (\d+\.\d+\.\d+)"),
                     "The headers of the C library, for the compilers"),
    "base": ("..", REST, KERNEL, "The settings, services and start-up files of PrismOS, and prkg"),
}
# With `base`, a system that starts and can install the rest.
BASE = ("bash binutils busybox coreutils curl diffutils findutils gcc-libs kernel libc loader ncurses "
        "prismos-programs python").split()
# what a program needs without naming it: fontconfig for Java's text, and a kernel that
# reserves memory as the JVM does
OPENS = {"openjdk17": ("glib", "kernel>=0.6.7-2")}
# directories that stay empty, which the programs write in
DIRS = {"glib": ("var/lib/dbus", "var/cache/fontconfig", "usr/share/fonts"), "xserver": ("var/lib/xkb", "var/log"),
        "base": ("dev", "proc", "sys", "tmp", "root", "var/empty", "var/run", "var/log", "home/live")}
MODES = {"tmp": 0o1777}
# next to the programs in build/, not for the image; libstdc++ goes under its short name
SKIP = re.compile(r".*\.(list|la|pyc)|.*-gdb\.py|libstdc\+\+\.so(\.6\.0\.\d+)?").fullmatch


def version_of(name):
    path, pattern = PACKAGES[name][2]
    with open(os.path.join(REPO, path)) as f:
        found = re.search(pattern, f.read(), re.M)
    if not found:
        sys.exit("mkprkgs: no version of %s in %s" % (name, path))
    return re.sub(r"_(\d)", r".\1", found[1]).replace("_P", "p")      # OpenSSH's 10_6_P2


def files_of(name, source, native):
    """{path in the image: file here} of a package; None: not built."""
    part, pairs = PACKAGES[name][:2]
    if pairs == REST:                           # see rest()
        return {} if native else None
    shared = SYSROOT in [p[0] for p in pairs]
    if not native and (shared or part.startswith("..")):
        return None
    base = os.path.join(source, part) if native else source
    files = {}
    for tree, to in pairs:
        if tree == "*.kmod":
            to = to % version_of(name)
            files.update({to + "/" + f: os.path.join(base, f) for f in os.listdir(base) if f.endswith(".kmod")})
            continue
        src = os.path.join(base, tree)
        if not os.path.lexists(src):
            return None
        if not os.path.isdir(src):
            files[to] = src
        for top, dirs, names in os.walk(src):
            names += [d for d in dirs if os.path.islink(os.path.join(top, d))]
            dirs[:] = [d for d in dirs if d not in ("selfhost", "__pycache__")]
            for f in names:
                if not SKIP(f):
                    rel = os.path.normpath(os.path.join(to, os.path.relpath(os.path.join(top, f), src)))
                    # a link to there in the image
                    rel = rel.replace("usr/share/X11/app-defaults/", "etc/X11/app-defaults/")
                    files.setdefault(rel, os.path.join(top, f))
    return files


def image_links(build):
    """(path, target) of the links of the images, but Alpine's."""
    links = []
    for tree in "root", "root-dev":
        root = os.path.join(build, tree)
        for top, dirs, names in os.walk(os.path.join(root, "usr")):
            if top == os.path.join(root, "usr") and "linux" in dirs:
                dirs.remove("linux")
            for f in names + dirs:
                if os.path.islink(os.path.join(top, f)):
                    links.append((os.path.relpath(os.path.join(top, f), root), os.readlink(os.path.join(top, f))))
    return links


def share_out(source, native, build):
    """{package: {path: file here, or ("link", target)}}, each path once."""
    owner, packages = {}, {}
    for name in PACKAGES:
        files = files_of(name, source, native)
        if files is None:
            continue
        packages[name] = {}
        for rel, here in files.items():
            if rel not in owner:
                owner[rel] = name
                packages[name][rel] = here
    links, more = image_links(build), True
    while more:                                 # a link may name a link
        more = False
        for rel, target in links:
            to = os.path.normpath(os.path.join(os.path.dirname(rel), target)).lstrip("/")
            to = re.sub(r"^(s?bin|lib)/", r"usr/\1/", to).replace("usr/sbin/", "usr/bin/")
            if rel not in owner and to in owner:
                owner[rel] = owner[to]
                packages[owner[to]][rel] = ("link", target)
                more = True
    if native and all(name in packages for name in PACKAGES):   # else what lacks looks like a leftover
        rest(owner, packages, build)
    return owner, packages


def rest(owner, packages, build):
    """The files of the image that no package has: its settings and scripts,
    from the sources where they are there, for the image may be older."""
    root = os.path.join(build, "root")
    fresh = {"usr/bin/prkg": "tools/prkg.py", "boot/loader.conf": "sys/boot/conf/loader.conf"}
    made = ("etc/passwd", "etc/group", "etc/termcap")       # mk/image.mk adds to these
    files = {}
    for tree in root, os.path.join(REPO, "usr", "rootfs"):
        for top, dirs, names in os.walk(tree):
            if top == os.path.join(root, "usr"):
                dirs.remove("linux")
            for f in names + [d for d in dirs if os.path.islink(os.path.join(top, d))]:
                rel = os.path.relpath(os.path.join(top, f), tree)
                if rel not in made or tree == root:
                    files[rel] = os.path.join(top, f)
    for rel in ("README.md", "root/test.txt", "home/live/test.txt", "usr/linux/README.md"):
        files.pop(rel, None)
    files.update({rel: os.path.join(REPO, here) for rel, here in fresh.items()})
    for rel, here in sorted(files.items()):
        # /bin and the others are links, which an installer makes; selfhost/ is for a test
        if rel in owner or "/" not in rel or "/selfhost/" in rel:
            continue
        name = "libc-headers" if rel.startswith(("usr/include/", "usr/lib/gcc/", "usr/share/prismos/")) else "base"
        if not os.path.islink(here):
            with open(here, "rb") as f:
                if f.read(4) in (b"\x7fELF", b"!<ar"):
                    sys.exit("mkprkgs: %s is compiled, and in no package" % rel)
        owner[rel] = name
        packages[name][rel] = here


def depends(name, files, owner, build):
    """The packages with the libraries these programs name."""
    readelf = os.path.join(build, "toolchain", "usr", "bin", "x86_64-prismos-readelf")
    elf = []
    for here in files.values():
        if isinstance(here, str) and not os.path.islink(here):
            with open(here, "rb") as f:
                if f.read(4) == b"\x7fELF" and not here.endswith((".o", ".kmod")):
                    elf.append(here)
    needs = set(BASE if name == "base" else OPENS.get(name, ()))
    own = {os.path.basename(rel) for rel in files}
    if elf:
        text = subprocess.run([readelf, "-dW", *elf], capture_output=True, text=True, check=True).stdout
        for lib in set(re.findall(r"\(NEEDED\).*\[(.+)\]", text)):
            rel = "usr/lib/" + lib
            if lib in own or os.path.lexists(os.path.join(build, "root", rel)):
                continue
            if rel not in owner:
                sys.exit("mkprkgs: %s needs %s, which is in no package" % (name, lib))
            needs.add(owner[rel])
    return " ".join(sorted(needs - {name}))


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("names", nargs="*", metavar="name", help=" ".join(PACKAGES))
    ap.add_argument("-o", dest="out", default=os.path.join(REPO, "build", "prkgs"))
    ap.add_argument("--from", dest="source", default=os.path.join(REPO, "build"))
    ap.add_argument("--release", default="1", help="to raise when the same version is built again")
    ap.add_argument("--key", help="the secret key that signs the index (prkg keygen)")
    o = ap.parse_args()
    for n in o.names:
        if n not in PACKAGES:
            sys.exit("mkprkgs: no package %s (there are: %s)" % (n, " ".join(PACKAGES)))
    prkg = [sys.executable, os.path.join(REPO, "tools", "prkg.py")]
    build = os.path.join(REPO, "build")
    native = os.path.basename(os.path.normpath(o.source)) == "selfbase"
    owner, packages = share_out(o.source, native, build)
    for name in o.names or PACKAGES:
        if not packages.get(name):
            if o.names:
                sys.exit("mkprkgs: %s is not built in %s" % (name, o.source))
            print("%-16s not built" % name)
    names = [n for n in o.names or PACKAGES if packages.get(n)]
    if not names:
        sys.exit("mkprkgs: nothing is built in %s" % o.source)
    os.makedirs(o.out, exist_ok=True)

    def make(name):
        with tempfile.TemporaryDirectory(dir=o.out) as root:
            for rel, here in packages[name].items():
                to = os.path.join(root, rel)
                os.makedirs(os.path.dirname(to), exist_ok=True)
                if isinstance(here, tuple):
                    os.symlink(here[1], to)
                else:
                    shutil.copy2(here, to, follow_symlinks=False)
            for d in DIRS.get(name, ()):
                os.makedirs(os.path.join(root, d), exist_ok=True)
            alias = os.path.join(root, "usr/share/X11/locale/locale.alias")
            if os.path.exists(alias):           # our C locale is UTF-8: as mk/image.mk
                with open(alias, encoding="latin-1") as f:
                    text = re.sub(r"^(POSIX:?\s+)C$", r"\1en_US.UTF-8", f.read(), flags=re.M)
                with open(alias, "w", encoding="latin-1") as f:
                    f.write(text + "C\ten_US.UTF-8\nC:\ten_US.UTF-8\n")
            for top, dirs, _ in os.walk(root):  # whatever the umask
                for d in dirs:
                    if not os.path.islink(os.path.join(top, d)):
                        os.chmod(os.path.join(top, d), MODES.get(os.path.relpath(os.path.join(top, d), root), 0o755))
            subprocess.run(prkg + ["build", root, "--name", name, "--version", "%s-%s" % (version_of(name), o.release),
                                   "--description", PACKAGES[name][3], "-o", o.out,
                                   "--depends", depends(name, packages[name], owner, build)], check=True)

    with concurrent.futures.ThreadPoolExecutor(4) as pool:
        list(pool.map(make, names))
    subprocess.run(prkg + ["index", o.out] + (["--key", o.key] if o.key else []), check=True)


if __name__ == "__main__":
    main()
