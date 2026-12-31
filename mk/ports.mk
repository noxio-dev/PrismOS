#- Ports: binutils, gcc, bash, busybox, nano, C++, Xorg

# ---- phase 4.1: the binutils utilities as PrismOS programs --------------------
# usr/ports/binutils cross-builds ar, ranlib, strip, objdump and nm -- and, since
# phase 5.1, the native assembler `as` and linker `ld` -- for
# x86_64-prismos (binutils 2.44, --host=x86_64-prismos, the same triplet
# the toolchain teaches it) and links each one as the static PIE the
# kernel's loader expects.  The build runs on the cross binutils itself:
# AR / RANLIB archive libbfd and friends, the cross strip stages the five,
# and verify.sh disassembles them through the prefixed objdump / nm /
# readelf.  The mlibc port checksum is a dependency because the port owns
# the libc surface the tools need (the glibc option's getopt_long, phase
# 4.1's addition) -- an edited sysdep rebuilds the library, and this
# stamp follows.
#
#   make binutils   the tools into build/binutils-out, verified, plus the
#                   inputs of 5.1's proof in build/binutils-out/selfhost
#   make root       installs them into the image's /usr/bin below, the
#                   proof's inputs into /usr/share/prismos/selfhost

BINUTILS_PORT_FILES := $(shell find usr/ports/binutils -type f | sort)

binutils: $B/binutils.stamp
$B/binutils.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $(BINUTILS_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/binutils/build.sh
	@touch $@

# ---- phase 5.2: the native gcc ---------------------------------------------------
# usr/ports/gcc-native cross-builds gcc 14.2.0's compiler proper (cc1, cc1plus,
# collect2 and the gcc / g++ / cpp drivers) for x86_64-prismos, host = target:
# the compiler that runs ON PrismOS and produces PrismOS code.  The runtime
# (libgcc, libstdc++, the crt objects) is not rebuilt: the dev image already
# embeds the cross-built one where the native driver looks.  Dev image only
# (the programs weigh tens of MiB): `make root` is untouched.
#
#   make gccnative   build/gcc-native-out, verified
#   make devroot     merges it into the dev tree (devroot.sh)
#   make devtest     QEMU: gcc / g++ compile, link and run a program on the target

GCCNATIVE_PORT_FILES := $(shell find usr/ports/gcc-native -type f | sort)

gccnative: $B/gcc-native.stamp
$B/gcc-native.stamp: $B/toolchain/usr/.stamp $B/binutils.stamp $B/cxx.stamp $(GCCNATIVE_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/gcc-native/build.sh
	@touch $@

# ---- phase 4.4: the userspace built with the PrismOS toolchain ----------------
# usr/ports/userland cross-builds GNU make, coreutils (one binary, symlinked per
# program), diffutils, findutils and pkg-config for x86_64-prismos, the way
# usr/ports/binutils does (prism-cc driver, static PIEs under the loader's 4 MiB
# cap).  Everything installs in /usr/bin, as on Linux; BusyBox is still built
# whole (`busybox ls` works) but the root rule links an applet only where no
# GNU program already owns the name.
#
#   make userland   build/userland-out, verified
#   make root       installs them into the image below

USERLAND_PORT_FILES := $(shell find usr/ports/userland -type f | sort)

userland: $B/userland.stamp
$B/userland.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $(USERLAND_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/userland/build.sh
	@touch $@

# ---- the bash port: GNU bash 5.3, the real shell ------------------------------
# usr/ports/bash cross-builds bash 5.3 for x86_64-prismos -- readline and
# GNU termcap are part of bash's own tree and are welded in, one static
# PIE under the kernel's 4 MiB whole-file read.  Bash's start-up found
# three mlibc gaps (getresuid / getresgid / gethostname), so the port
# grew them in usr/ports/mlibc rather than patching bash.  The image gets
# /usr/bin/bash and a /etc/termcap entry generated from usr/ports/nano/
# prism.src by the host tic's -C mode (bash's bundled termcap reads the
# termcap database; readline's line editor needs it).  /usr/bin/sh stays
# BusyBox's ash on purpose: the scripts and the boot tests keep the shell
# they were written against, and `bash` is there when you want it.
#
#   make bash         build/bash-out/{bash,termcap}, verified + smoked
#   make bashtest     the host-side proof: the cross bash under prism_emu
#                     against the host's own bash, text for text
#   make root         installs the shell into /usr/bin and the termcap
#                     into /etc below

BASH_PORT_FILES := $(shell find usr/ports/bash -type f | sort)

bash: $B/bash.stamp
$B/bash.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $(BASH_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/bash/build.sh
	@touch $@

bashtest: $B/bash.stamp
	$(PYTHON) tests/bash_test.py $B/bash-out/bash

# ---- phase 3.4: BusyBox and a userspace shell ------------------------------
# usr/ports/busybox cross-builds busybox 1.37.0 (the committed minimal config:
# ash + the roadmap's applet list) as one static PIE against the mlibc
# sysroot -- which this phase turned the linux + bsd options on for
# (mount(2) / statfs(2) / the mntent family, the tags the `mount` and `df`
# applets speak through), and taught the seven syscalls the applets found
# missing (fchdir fsync chmod fchmod wait4 getrusage utimensat, numbers
# 62..68).  The mlibc port checksum is a dependency like binutils': an
# edited sysdep rebuilds the library, and this stamp follows.
#
#   make busybox      the one binary into build/busybox-out, verified
#   make root         installs it and the applet symlinks into /usr/bin
#                     below; init spawns it as the session shell (3.4.5)
#   make busyboxtest  the emulated proof: every single-process applet run
#                     under prism_emu against a host busybox of the same
#                     tarball and config (no QEMU needed)

BUSYBOX_PORT_FILES := $(shell find usr/ports/busybox -type f | sort)

busybox: $B/busybox.stamp
$B/busybox.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $(BUSYBOX_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/busybox/build.sh
	@touch $@

NCURSES_PORT_FILES := $(shell find usr/ports/ncurses -type f | sort)

.PHONY: ncurses
ncurses: $B/ncurses.stamp
$B/ncurses.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $(NCURSES_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/ncurses/build.sh
	@touch $@
	
# ---- phase 4.2: nano, a full-screen editor on the console -------------------
# usr/ports/nano cross-builds GNU nano 9.3 on ncurses 6.6 -- the curses layer
# is part of the port and ships DYNAMIC: ncurses builds both models
# (libncursesw.a for the static twin, the DSO libncursesw.so.6 -- SONAME
# libncursesw.so.6 -- for the image), then nano twice against the port's
# own sysroot, the dynamic PIE for the image (PT_INTERP /lib/ld.so,
# DT_NEEDED libc.so + libncursesw.so.6, BIND_NOW) and a static twin that
# stays out of it (the smoke vehicle prism_emu can run).  Both stripped
# under the kernel's 4 MiB whole-file read -- plus the TERM=prism
# terminfo entry, the host tic compiling usr/ports/nano/prism.src (the
# faithful description of what console/ansi.rs implements, keymap strings
# included).  The mlibc port checksum is a dependency like the other
# ports': an edited sysdep (or the UTF-8 charcode patch) rebuilds the
# library, and this stamp follows.
#
#   make nano         build/nano-out/{nano,libncursesw.so.6,terminfo},
#                     the couple verified + the twin smoked
#   make root         installs the editor into /usr/bin, the DSO beside
#                     ld.so and libc.so in /usr/lib, the entry into
#                     /usr/share/terminfo/p/prism below

NANO_PORT_FILES := $(shell find usr/ports/nano -type f | sort)

nano: $B/nano.stamp
$B/nano.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/ncurses.stamp $(NANO_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/nano/build.sh
	@touch $@

# ---- htop: upstream htop 3.5.3 on the ncurses port ---------------------------
# usr/ports/htop cross-builds upstream htop 3.5.3 as a dynamic PIE against
# libncursesw.so.6 and libc.so, using the ncurses port's headers/archive
# and a small prism-cc wrapper.  The prismos patch only removes the
# <syscall.h>/SYS_capget use mlibc cannot provide and falls back to
# /proc/<pid>/stat when task/ does not exist.
#
#   make htop        build/htop-out/htop, verified
#   make root        installs it into /usr/bin/htop

HTOP_PORT_FILES := $(shell find usr/ports/htop -type f | sort)

.PHONY: htop
htop: $B/htop.stamp
$B/htop.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/ncurses.stamp $(HTOP_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/htop/build.sh
	@touch $@

# ---- btop: upstream btop 1.4.8 on the C++ runtime port -------------------------
# usr/ports/btop cross-builds upstream btop 1.4.8 as a dynamic PIE against
# libstdc++.so.6, libm.so, libgcc_s.so.1 and libc.so.  The prismos patch
# replaces pthread_timedjoin_np with pthread_join and extends the __linux__
# guards to __prismos__ so Config::freq_mode exists.
#
#   make btop        build/btop-out/btop, verified
#   make root        installs it into /usr/bin/btop

BTOP_PORT_FILES := $(shell find usr/ports/btop -type f | sort)

.PHONY: btop
btop: $B/btop.stamp
$B/btop.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/cxx.stamp $(BTOP_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/btop/build.sh
	@touch $@

# doom's data: the shareware IWAD is not redistributable, so the build
# does not fetch it -- the user drops one in the tree and the root
# target copies it into the image at the directory doom's d_iwad.c
# search starts from (the cwd the port chdir()s to).  A doom1.wad or
# doom.wad at the repo root is picked up automatically; anything else,
# spell it on the make line (make DOOM_WAD=/path/to/doom2.wad root).
# Without one the image still builds and /usr/bin/doom still runs -- it
# exits with the game's own "no IWAD found" report.
DOOM_WAD ?= $(firstword $(wildcard doom1.wad DOOM1.WAD doom.wad))
DOOM_PORT_FILES := $(shell find usr/pkg/doom/src/main.c usr/pkg/doom/prism.toml | sort)

# ---- phase 4.3: C++ -- libstdc++ with threads, the shared libgcc ---------------
# usr/ports/libstdcxx is the "gcc pass 2": a second gcc build, after mlibc,
# that the bootstrap compiler of usr/ports/toolchain could not be -- it has
# headers to compile against, the posix thread model (mlibc's pthreads,
# phase 4.2), and the shared libgcc.  It installs libgcc_s.so.1 and
# libstdc++.so.6 into the toolchain, then builds /usr/bin/cxxtest (iostream,
# exceptions, std::thread: the roadmap's hello.cpp) as a dynamic PIE and
# verifies the three: the thread model, the ELF shape, every DT_NEEDED
# shipped, and the symbol closure -- a gap in libc.so is named at build
# time, not found at boot.  The triplet patch and the port's own build
# script are dependencies: an edited patch rebuilds the compiler, and this
# stamp follows.  Needs the REAL cross toolchain (`sh
# usr/ports/toolchain/build.sh`) -- not the bootstrap wrappers -- and the
# toolchain's dynamic half (libc.so).
#
#   make cxx         build/cxx-out/{libstdc++.so.6,libgcc_s.so.1,cxxtest},
#                    verified (the long one: a second gcc build)
#   make cxxprep     the host-side self-test of usr/ports/libstdcxx/prep.py (no
#                    toolchain, no network): the anchors of the libstdc++
#                    configure edits, against fixtures
#   make root        installs the three into the image: /usr/bin/cxxtest,
#                    the two libraries beside libc.so in /usr/lib

CXX_PORT_FILES := $(shell find usr/ports/libstdcxx -type f | sort)

cxx: $B/cxx.stamp
$B/cxx.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $(CXX_PORT_FILES) \
		usr/ports/toolchain/patches/gcc-14.2.0-prismos.patch usr/ports/toolchain/verify.sh
	@mkdir -p $(@D)
	sh usr/ports/libstdcxx/build.sh
	@touch $@

cxxprep:
	$(PYTHON) -I usr/ports/libstdcxx/prep.py --selftest

# ---- Xorg, step 1: util-macros, xorgproto, xtrans -----------------------------
# usr/ports/xorg installs the three architecture-independent packages every
# later X port configures against (xorg-macros.m4, the protocol headers,
# the transport sources, and their .pc files) into its own sysroot,
# build/xorg-native/sysroot.  They are built with the host's tools: no
# target compiler is involved, so this stamp does not depend on the
# toolchain, and nothing is installed into the image.
#
#   make xorg         fetch, install into the sysroot, verify

XORG_PORT_FILES := $(shell find usr/ports/xorg -type f | sort)

xorg: $B/xorg.stamp
$B/xorg.stamp: $(XORG_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/xorg/build.sh
	@touch $@

# ---- Xorg, step 2: libdrm ----------------------------------------------------
# usr/ports/libdrm cross-builds libdrm 2.4.124 with meson, core library only (no
# GPU driver), after a patch that takes its `#ifdef __linux__` branches --
# the /sys/dev/char node discovery the kernel's sysfs serves -- for
# __prismos__ too.  The compiler of its cross file is the port's own
# prism-cc driver (x86_64-prismos-gcc does not link by itself).  It
# installs into the same sysroot as usr/ports/xorg, build/xorg-native/sysroot,
# and builds build/libdrm-out/drmtest, the milestone-M3 program; nothing
# goes into the image.  The libdrm tarball is not fetched through the
# network if it is already in build/xorg-src.  The mlibc port checksum is
# a dependency like the other ports': an edited sysdep rebuilds the
# library, and this stamp follows.
#
#   make libdrm       fetch + patch, meson setup / build / install,
#                     verify, build drmtest
#   LIBDRM_LIBRARY=both make libdrm   also builds libdrm.so.2.124.0

LIBDRM_PORT_FILES := $(shell find usr/ports/libdrm -type f | sort)

libdrm: $B/libdrm.stamp
$B/libdrm.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $(LIBDRM_PORT_FILES)
	@mkdir -p $(@D)
	# both: Xorg's modesetting driver links libdrm.so.2
	LIBDRM_LIBRARY=$(or $(LIBDRM_LIBRARY),both) sh usr/ports/libdrm/build.sh
	@touch $@

# ---- Xorg, step 3: pixman ----------------------------------------------------
# usr/ports/pixman cross-builds pixman 0.44.2 with meson (no patch needed on
# x86), through the same prism-cc driver as libdrm.  It installs into the
# same sysroot as usr/ports/xorg, build/xorg-native/sysroot, and builds
# build/pixman-out/pixmantest; nothing goes into the image.  The tarball is
# not fetched through the network if it is already in build/xorg-src.
#
#   make pixman       fetch, meson setup / build / install, verify,
#                     build pixmantest
#   PIXMAN_LIBRARY=both make pixman   also builds libpixman-1.so
#   PIXMAN_SIMD=off make pixman       no mmx / sse2 / ssse3

PIXMAN_PORT_FILES := $(shell find usr/ports/pixman -type f | sort) usr/ports/libdrm/prism-cc

pixman: $B/pixman.stamp
$B/pixman.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $(PIXMAN_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/pixman/build.sh
	@touch $@

# ---- Xorg, step 4: zlib, FreeType, libfontenc, libXfont2 ---------------------
# usr/ports/xfont cross-builds the font stack xorg-server's xfree86 DDX
# configures against (xfont2.pc pulls the other three in): zlib 1.3.1
# (nothing in the tree built it before), FreeType 2.13.3 (meson),
# libfontenc 1.1.8 and libXfont2 2.0.7 (autotools, --host=x86_64-prismos,
# config.sub taught the triplet), all static, through libdrm's prism-cc
# driver.  They install into the same sysroot as usr/ports/xorg,
# build/xorg-native/sysroot, and the port builds build/xfont-out/xfonttest;
# nothing goes into the image.  libXfont2 configures against fontsproto and
# xtrans, so `make xorg` runs first.
#
#   make xfont        fetch, build the four, verify, build xfonttest
#   XFONT_FT_ZLIB=system make xfont   FreeType links the zlib built here
#                                     instead of its own inflate

XFONT_PORT_FILES := $(shell find usr/ports/xfont -type f | sort) usr/ports/libdrm/prism-cc

xfont: $B/xfont.stamp
$B/xfont.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/xorg.stamp $(XFONT_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/xfont/build.sh
	@touch $@

# ---- GLib/GIO: the foundation of the GTK3/XFCE chain -------------------------
# usr/ports/glib cross-builds GLib 2.82.4 (GLib, GObject, GIO, GModule, GThread,
# GIRepository) for x86_64-prismos, static + shared, through
# usr/ports/xserver/prism-dyncc.  The port first installs minimal iconv and
# libintl shims (mlibc has neither), then libffi 3.4.7 and PCRE2 10.45 (8-bit,
# no JIT) with autotools, then GLib with the meson cross file.  Everything
# installs with --prefix=/usr into the shared port sysroot,
# build/xorg-native/sysroot (on top of zlib from `make xfont`).  The shared
# libraries are copied into the image's /usr/lib by image.mk when WITH_XORG=1.
#
#   make glib         fetch, compat, libffi, pcre2, glib, verify, build glibtest

GLIB_PORT_FILES := $(shell find usr/ports/glib -type f ! -name '*.md' | sort) \
	usr/ports/libdrm/prism-cc usr/ports/xserver/prism-dyncc

glib: $B/glib.stamp
$B/glib.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/xfont.stamp $(GLIB_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/glib/build.sh
	@touch $@

# ---- GTK3's dependencies: D-Bus, XML, fonts, text and drawing ----------------
# usr/ports/gtk-deps cross-builds expat, dbus, libxml2, fontconfig, fribidi,
# harfbuzz, cairo and pango into the shared port sysroot, on top of GLib and
# the X libraries.  Not a dependency of the image: image.mk takes the libraries
# (with every *.so* of the sysroot), the D-Bus programs and the configuration
# files when they are built.
#
#   make gtk-deps     every stage, and gtkdeps-test

GTKDEPS_PORT_FILES := $(shell find usr/ports/gtk-deps -type f ! -name '*.md' | sort) \
	usr/ports/libdrm/prism-cc usr/ports/xserver/prism-dyncc usr/ports/mesa/prism-cc

gtk-deps: $B/gtk-deps.stamp
$B/gtk-deps.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/xfont.stamp $B/xcore.stamp $B/glib.stamp $(GTKDEPS_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/gtk-deps/build.sh
	@touch $@

# ---- GTK3 ---------------------------------------------------------------------
# usr/ports/gtk3 cross-builds the X libraries GTK3 still missed, libepoxy,
# gdk-pixbuf, at-spi2-core and GTK 3.24, and fetches the DejaVu fonts.  Like
# gtk-deps it is optional: in the image once it is built.
#
#   make gtk3         every stage, and gtktest

GTK3_PORT_FILES := $(shell find usr/ports/gtk3 -type f ! -name '*.md' | sort) \
	usr/ports/xserver/prism-dyncc usr/ports/mesa/prism-cc

gtk3: $B/gtk3.stamp
$B/gtk3.stamp: $B/gtk-deps.stamp $B/libpng.stamp $B/libjpeg.stamp $B/libxcursor.stamp $B/xcalc.stamp $B/xdpyinfo.stamp $(GTK3_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/gtk3/build.sh
	@touch $@

# ---- xfwm4 --------------------------------------------------------------------
# usr/ports/xfwm4 cross-builds XFCE's window manager and what it needs
# (libxfce4util, xfconf, libxfce4ui, libwnck).  Optional too: once it is built,
# the image starts X with it, on a D-Bus session bus, instead of twm.
#
#   make xfwm4        every stage

XFWM4_PORT_FILES := $(shell find usr/ports/xfwm4 -type f ! -name '*.md' | sort) \
	usr/ports/xserver/prism-dyncc

xfwm4: $B/xfwm4.stamp
$B/xfwm4.stamp: $B/gtk3.stamp $(XFWM4_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/xfwm4/build.sh
	@touch $@

# ---- XFCE ---------------------------------------------------------------------
# usr/ports/xfce cross-builds XFCE's panel, its settings, the menu and an icon
# theme on top of xfwm4.  Optional too: once it is built, X starts with it.
#
#   make xfce         every stage

XFCE_PORT_FILES := $(shell find usr/ports/xfce -type f ! -name '*.md' | sort)

xfce: $B/xfce.stamp
$B/xfce.stamp: $B/xfwm4.stamp $(XFCE_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/xfce/build.sh
	@touch $@

# ---- The programs of the desktop ----------------------------------------------
# usr/ports/xfce-apps cross-builds a terminal (VTE), the file manager, the
# desktop icons, two editors, a task manager and a picture viewer on top of
# XFCE.  Optional too: in the image once it is built.
#
#   make xfce-apps    every stage

XFCE_APPS_PORT_FILES := $(shell find usr/ports/xfce-apps -type f ! -name '*.md' | sort)

xfce-apps: $B/xfce-apps.stamp
$B/xfce-apps.stamp: $B/xfce.stamp $(XFCE_APPS_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/xfce-apps/build.sh
	@touch $@

# ---- Xorg, step 2: libxcvt, libxkbfile ---------------------------------------
# usr/ports/xkbcvtfile cross-builds libxcvt (meson) and libxkbfile
# (autotools, --host=x86_64-prismos) against xorgproto and the mlibc
# sysroot through libdrm's prism-cc driver.  Both install into the same
# sysroot as usr/ports/xorg, build/xorg-native/sysroot; nothing goes into
# the image.  Requires `make xorg` first for protocol headers and macros, and
# `make xcore` for libxkbfile (it configures against x11.pc).
#
#   make xkbcvtfile   fetch, build libxcvt and libxkbfile, verify

XKBCVTFILE_PORT_FILES := $(shell find usr/ports/xkbcvtfile -type f | sort) usr/ports/libdrm/prism-cc

xkbcvtfile: $B/xkbcvtfile.stamp
$B/xkbcvtfile.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/xorg.stamp $B/xcore.stamp $(XKBCVTFILE_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/xkbcvtfile/build.sh
	@touch $@

# ---- Xorg, step 6: xcore (libX11 and its dependencies) ---------------------------
# usr/ports/xcore (see its README) was not wired to a make target yet; xkbcomp
# below needs x11.pc.  Same recipe as `make xfont`.
#
#   make xcore        fetch, build the five libraries, verify, build xcoretest

XCORE_PORT_FILES := $(shell find usr/ports/xcore -type f | sort) usr/ports/libdrm/prism-cc

xcore: $B/xcore.stamp
$B/xcore.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/xorg.stamp $(XCORE_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/xcore/build.sh
	@touch $@

# ---- Xorg, steps 7-8: xkbcomp + xkeyboard-config, then xorg-server (M4) --------
# usr/ports/xkbcomp cross-builds xkbcomp 1.4.7 (static PIE) and installs the
# xkeyboard-config 2.43 data with the host's meson, into build/xkbcomp-out/root:
# the server execs xkbcomp at start-up, even with no input device.
# usr/ports/xserver cross-builds xorg-server 21.1.12 (meson, patched for
# __prismos__, dynamic PIE --export-dynamic through usr/ports/xserver/prism-dyncc)
# with the modesetting driver and the shadow fb, into build/xserver-out/root
# (Xorg, modules, libdrm.so.2, xorg.conf).  Neither installs into the image.
# Order: make xorg xfont xcore xkbcvtfile pixman openssl, then
# `LIBDRM_LIBRARY=both make libdrm`, then make xkbcomp xserver.
#
#   make xkbcomp      fetch, build xkbcomp, install the xkb data, verify
#   make xserver      fetch + patch, deps, meson setup / build / install, verify

XKBCOMP_PORT_FILES := $(shell find usr/ports/xkbcomp -type f | sort) usr/ports/libdrm/prism-cc

xkbcomp: $B/xkbcomp.stamp
$B/xkbcomp.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/xcore.stamp $B/xkbcvtfile.stamp $(XKBCOMP_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/xkbcomp/build.sh
	@touch $@

XSERVER_PORT_FILES := $(shell find usr/ports/xserver -type f | sort) usr/ports/libdrm/prism-cc

xserver: $B/xserver.stamp
$B/xserver.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/xorg.stamp $B/libdrm.stamp $B/pixman.stamp $B/xfont.stamp $B/xcore.stamp $B/xkbcvtfile.stamp $B/openssl.stamp $B/mesa.stamp $(XSERVER_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/xserver/build.sh
	@touch $@

# ---- Xorg, step 9a: libevdev + mtdev, the input libraries ----------------------
# usr/ports/xinput cross-builds libevdev 1.13.6 (meson, prismos patch:
# the bundled kernel headers are read from the linux tree) and mtdev
# 1.1.7 (autotools) -- both models (archive + DSO) into the shared
# sysroot build/xorg-native/sysroot, then evdevtest, the in-guest proof
# that the kernel's evdev ABI speaks libevdev (tests/xinput_test.py).
# The xf86-input-evdev driver itself is a later stage of this port.
#   make xinput       fetch, build the two libraries, verify, build evdevtest

XINPUT_PORT_FILES := $(shell find usr/ports/xinput -type f | sort) usr/ports/libdrm/prism-cc

xinput: $B/xinput.stamp
$B/xinput.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $(XINPUT_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/xinput/build.sh
	@touch $@

# usr/ports/xf86-input-evdev cross-builds upstream xf86-input-evdev 2.11.0
# against libevdev, mtdev, and the xorg-server SDK, producing evdev_drv.so.
XF86_INPUT_EVDEV_PORT_FILES := $(shell find usr/ports/xf86-input-evdev -type f | sort) usr/ports/libdrm/prism-cc

xf86-input-evdev: $B/xf86-input-evdev.stamp
$B/xf86-input-evdev.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/xserver.stamp $B/xinput.stamp $(XF86_INPUT_EVDEV_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/xf86-input-evdev/build.sh
	@touch $@

# ---- Xorg, step 10: Mesa (software OpenGL / GLX) --------------------------------
# usr/ports/mesa cross-builds Mesa 24.3.4 (x11 platform, softpipe gallium,
# glx=dri with direct rendering), plus libxshmfence 1.3.3 and libXxf86vm
# 1.1.6, through usr/ports/mesa/prism-cc.  Installs libGL.so.1,
# libglapi.so.0, libgallium-24.3.4.so, GL headers and gl.pc/dri.pc into
# build/xorg-native/sysroot; `make root` ships the DSOs.
#
#   make mesa         fetch + patch, deps, meson setup / build / install, verify

MESA_PORT_FILES := $(shell find usr/ports/mesa -type f | sort) usr/ports/xserver/prism-dyncc

mesa: $B/mesa.stamp
$B/mesa.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/cxx.stamp $B/xorg.stamp $B/libdrm.stamp $B/pixman.stamp $B/xcore.stamp $B/xeyes.stamp $(MESA_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/mesa/build.sh
	@touch $@

.PHONY: libxpm
libxpm: $(B)/libxpm.stamp

# libXext, libXt and libXmu are of the xeyes port
$(B)/libxpm.stamp: $B/xcore.stamp $B/xeyes.stamp
	sh usr/ports/libxpm/build.sh
	touch $@
	
.PHONY: libxaw
libxaw: $(B)/libxaw.stamp

$(B)/libxaw.stamp: $B/xcore.stamp $B/xeyes.stamp $(B)/libxpm.stamp
	sh usr/ports/libxaw/build.sh
	touch $@

# ---- xeyes (libICE, libSM, libXt, libXext, libXmu, libXrender, xeyes) -------
XEYES_PORT_FILES := $(shell find usr/ports/xeyes -type f | sort) usr/ports/libdrm/prism-cc usr/ports/xserver/prism-dyncc

xeyes: $B/xeyes.stamp
$B/xeyes.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/xorg.stamp $B/xcore.stamp $(XEYES_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/xeyes/build.sh
	@touch $@

# ---- xclock (libICE, libSM, libXt, libXext, libXmu, libXrender, libXpm, libXaw, xclock) -------
XCLOCK_PORT_FILES := $(shell find usr/ports/xclock -type f | sort) usr/ports/libdrm/prism-cc usr/ports/xserver/prism-dyncc

xclock: $B/xclock.stamp
$B/xclock.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/xorg.stamp $B/xcore.stamp $(XCLOCK_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/xclock/build.sh
	@touch $@

# ---- xcalc (libICE, libSM, libXt, libXext, libXmu, libXrender, libXpm, libXaw, xcalc) ---------
XCALC_PORT_FILES := $(shell find usr/ports/xcalc -type f | sort) usr/ports/libdrm/prism-cc usr/ports/xserver/prism-dyncc

xcalc: $B/xcalc.stamp
$B/xcalc.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/xorg.stamp $B/xcore.stamp $(XCALC_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/xcalc/build.sh
	@touch $@

# ---- xbitmaps --------------------------------------------------------------------------------
XBITMAPS_PORT_FILES := $(shell find usr/ports/xbitmaps -type f | sort)

xbitmaps: $B/xbitmaps.stamp
$B/xbitmaps.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/xorg.stamp $B/xcore.stamp $(XBITMAPS_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/xbitmaps/build.sh
	@touch $@

# ---- libxcursor ------------------------------------------------------------------------------
LIBXCURSOR_PORT_FILES := $(shell find usr/ports/libxcursor -type f | sort) usr/ports/xserver/prism-dyncc

libxcursor: $B/libxcursor.stamp
$B/libxcursor.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/xorg.stamp $B/xcore.stamp $(LIBXCURSOR_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/libxcursor/build.sh
	@touch $@

# ---- xkbtools: setxkbmap, xmodmap -------------------------------------------------------------
XKBTOOLS_PORT_FILES := $(shell find usr/ports/xkbtools -type f | sort) usr/ports/libdrm/prism-cc

.PHONY: xkbtools
xkbtools: $B/xkbtools.stamp
$B/xkbtools.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/xorg.stamp $B/xcore.stamp $B/xkbcvtfile.stamp $(XKBTOOLS_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/xkbtools/build.sh
	@touch $@

# ---- xclip: the X clipboard from the shell --------------------------------------------------
XCLIP_PORT_FILES := $(shell find usr/ports/xclip -type f | sort) usr/ports/libdrm/prism-cc

.PHONY: xclip
xclip: $B/xclip.stamp
$B/xclip.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/xorg.stamp $B/xcore.stamp $B/libxaw.stamp $(XCLIP_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/xclip/build.sh
	@touch $@

# ---- xsetroot --------------------------------------------------------------------------------
XSETROOT_PORT_FILES := $(shell find usr/ports/xsetroot -type f | sort) usr/ports/xserver/prism-dyncc

xsetroot: $B/xsetroot.stamp
$B/xsetroot.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/xorg.stamp $B/xcore.stamp $B/xbitmaps.stamp $B/libxcursor.stamp $(XSETROOT_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/xsetroot/build.sh
	@touch $@

# ---- libpng ----------------------------------------------------------------------------------
LIBPNG_PORT_FILES := $(shell find usr/ports/libpng -type f | sort) usr/ports/xserver/prism-dyncc

libpng: $B/libpng.stamp
$B/libpng.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/xorg.stamp $B/xcore.stamp $(LIBPNG_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/libpng/build.sh
	@touch $@

# ---- libjpeg ---------------------------------------------------------------------------------
LIBJPEG_PORT_FILES := $(shell find usr/ports/libjpeg -type f | sort) usr/ports/xserver/prism-dyncc

libjpeg: $B/libjpeg.stamp
$B/libjpeg.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/xorg.stamp $B/xcore.stamp $(LIBJPEG_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/libjpeg/build.sh
	@touch $@

# ---- imlib2 ----------------------------------------------------------------------------------
IMLIB2_PORT_FILES := $(shell find usr/ports/imlib2 -type f | sort) usr/ports/xserver/prism-dyncc

imlib2: $B/imlib2.stamp
$B/imlib2.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/xorg.stamp $B/xcore.stamp $B/xeyes.stamp $B/libpng.stamp $B/libjpeg.stamp $(IMLIB2_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/imlib2/build.sh
	@touch $@

# ---- feh -------------------------------------------------------------------------------------
FEH_PORT_FILES := $(shell find usr/ports/feh -type f | sort) usr/ports/xserver/prism-dyncc

feh: $B/feh.stamp
$B/feh.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/xorg.stamp $B/xcore.stamp $B/libpng.stamp $B/libjpeg.stamp $B/imlib2.stamp $(FEH_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/feh/build.sh
	@touch $@

TWM_PORT_FILES := usr/ports/twm/build.sh

twm: $B/twm.stamp

$B/twm.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/xorg.stamp $B/xcore.stamp $B/xeyes.stamp $(TWM_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/twm/build.sh
	@touch $@

.PHONY: xterm
xterm: $B/xterm.stamp

$B/xterm.stamp: usr/ports/xterm/build.sh \
                usr/ports/xserver/prism-dyncc \
                $B/ncurses.stamp \
                $(B)/libxaw.stamp \
                $(B)/libxpm.stamp
	sh usr/ports/xterm/build.sh
	touch $@

# ---- xdpyinfo: display information client -----------------------------------
# usr/ports/xdpyinfo builds libXtst 1.2.5 into the shared Xorg sysroot (its
# xtst.pc dependency) and stages build/xdpyinfo-out/usr/bin/xdpyinfo.
XDPYINFO_PORT_FILES := $(shell find usr/ports/xdpyinfo -type f | sort) usr/ports/xserver/prism-dyncc

.PHONY: xdpyinfo
xdpyinfo: $B/xdpyinfo.stamp
$B/xdpyinfo.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/xorg.stamp $B/xcore.stamp $B/xeyes.stamp $(XDPYINFO_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/xdpyinfo/build.sh
	@touch $@

# ---- xauth / xinit: X authority tool and the X session launcher -------------
# usr/ports/xauth stages build/xauth-out/usr/bin/xauth; usr/ports/xinit
# stages xinit, startx and /etc/X11/xinit/xinitrc.
XAUTH_PORT_FILES := $(shell find usr/ports/xauth -type f | sort)

.PHONY: xauth
xauth: $B/xauth.stamp
$B/xauth.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/xorg.stamp $B/xcore.stamp $B/xeyes.stamp $(XAUTH_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/xauth/build.sh
	@touch $@

# ---- glxgears: Mesa's OpenGL gears demo --------------------------------------
# usr/ports/glxgears builds glxgears.c from mesa-demos against libGL, libX11
# and libXext in the shared Xorg sysroot, staging build/glxgears-out/usr/bin.
GLXGEARS_PORT_FILES := $(shell find usr/ports/glxgears -type f | sort) usr/ports/xserver/prism-dyncc

.PHONY: glxgears
glxgears: $B/glxgears.stamp
$B/glxgears.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/mesa.stamp $B/xorg.stamp $B/xcore.stamp $B/xeyes.stamp $(GLXGEARS_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/glxgears/build.sh
	@touch $@

XINIT_PORT_FILES := $(shell find usr/ports/xinit -type f | sort)

.PHONY: xinit
xinit: $B/xinit.stamp
$B/xinit.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/xorg.stamp $B/xcore.stamp $(XINIT_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/xinit/build.sh
	@touch $@

# The applets the image carries as /usr/bin symlinks to busybox: the
# roadmap's own list (3.4.1's ash ls cat echo mkdir rm cp mv + 3.4.4's ps
# mount df grep sed awk tar vi) plus the small utilities a session leans
# on -- `time` among them: its report is the wait4 / rusage pair's proof,
# the new syscall 66 answering with the child's own user / system ticks.
# `sh` is in the list on purpose: busybox's ash owns the name now, what
# every #!/bin/sh and every PATH walk means on this system.
# Then every other applet the config enables (usr/ports/busybox/*.config: all
# that need no syscall or device PrismOS lacks) -- keep the two in step.
BUSYBOX_APPLETS := sh ash ls cat echo printf test [ mkdir rmdir rm cp mv ln \
                   touch chmod readlink pwd true false env sleep uname wc \
                   head tail id whoami basename dirname time ps top mount \
                   umount df grep sed awk tar vi loadkmap dumpkmap kbd_mode showkey hostname \
                   clear setsid cttyhack find chown chgrp login su adduser addgroup sync \
                   date which reboot poweroff kill tree \
                   [[ add-shell ar arch ascii base32 base64 bbconfig bunzip2 bzcat bzip2 \
                   cal chpasswd chvt cksum cmp comm cpio crc32 cryptpw cut dd deallocvt \
                   delgroup deluser diff dos2unix dpkg dpkg-deb du ed egrep envdir envuidgid \
                   expand expr factor fgconsole fgrep fold fsync getopt groups gunzip \
                   gzip halt hd hexdump hexedit hostid hush install ipcalc killall \
                   killall5 less link logname lzcat lzma lzop lzopcat makemime man md5sum \
                   mesg mkpasswd mktemp more mountpoint nl nohup od \
                   openvt passwd paste patch pgrep pidof pipe_progress pkill printenv pstree \
                   pwdx realpath reformime remove-shell reset resize rev rpm rpm2cpio \
                   run-parts scriptreplay seq setuidgid sha1sum sha256sum sha3sum \
                   sha512sum shred shuf sort split start-stop-daemon stat strings stty \
                   sulogin sum tac tee timeout tr ts tsort tty ttysize uncompress \
                   unexpand uniq unix2dos unlink unlzma unlzop unxz unzip usleep uudecode \
                   uuencode watch xargs xxd xz xzcat yes zcat


# ---- OpenSSL (libcrypto) and OpenSSH -------------------------------------------
# usr/ports/openssl cross-builds OpenSSL 3.5 LTS as static archives
# (libcrypto.a, libssl.a) into build/openssl-out/sysroot; nothing of it ships
# in the image.  usr/ports/openssh builds OpenSSH 10.6p2 on it: the clients
# (ssh scp sftp ssh-keygen ssh-keyscan ssh-agent ssh-add) and the server
# (sshd, sshd-session, sshd-auth, sftp-server) as static PIEs in
# build/openssh-out/{bin,sbin,libexec}, verified.  Sources are fetched at
# build time (OpenSSL's tarball by SHA-256, OpenSSH's git tag by commit).
#
#   make openssl                  build/openssl-out, verified
#   make openssh                  build/openssh-out, verified (runs openssl)
#   make WITH_OPENSSH=1 root      ... and install it in the image: ~30 MB, so
#                                 it is opt-in -- mind the root partition size
#   make OPENSSH_NO_CHROOT=1 openssh
#                                 apply the opt-in patch for a kernel without
#                                 chroot(2) (see usr/ports/openssh/README.md)

OPENSSL_PORT_FILES := $(shell find usr/ports/openssl -type f | sort)
OPENSSH_PORT_FILES := $(shell find usr/ports/openssh -type f | sort)
OPENSSH_NO_CHROOT ?= 0
WITH_OPENSSH ?= 1

openssl: $B/openssl.stamp
$B/openssl.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $(OPENSSL_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/openssl/build.sh
	@touch $@

# The patch choice is part of the build's state, like the WAD of the root.
$B/openssh.opts: FORCE
	@mkdir -p $(@D); echo 'nochroot=$(OPENSSH_NO_CHROOT)' > $@.new; \
	cmp -s $@.new $@ || mv $@.new $@; rm -f $@.new

openssh: $B/openssh.stamp
$B/openssh.stamp: $B/openssl.stamp $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/openssh.opts $(OPENSSH_PORT_FILES)
	@mkdir -p $(@D)
	OPENSSH_NO_CHROOT=$(OPENSSH_NO_CHROOT) sh usr/ports/openssh/build.sh
	@touch $@

# ---- curl: HTTPS from the command line ---------------------------------------
# usr/ports/curl builds curl as a static PIE on usr/ports/openssl's libssl,
# and stages Mozilla's CA certificates with it.  Sources are fetched at build
# time and checksummed.
#
#   make curl                     build/curl-out/root, verified (runs openssl)
#   make WITH_CURL=0 root         the image without it

CURL_PORT_FILES := $(shell find usr/ports/curl -type f | sort)

.PHONY: curl
WITH_CURL ?= 1

curl: $B/curl.stamp
$B/curl.stamp: $B/openssl.stamp $B/toolchain/usr/.stamp $B/mlibc-port.md5 $(CURL_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/curl/build.sh
	@touch $@

# ---- git ----------------------------------------------------------------------
# usr/ports/git builds git on the libcurl of `make curl`.
#
#   make git                      build/git-out/root, verified
#   make WITH_GIT=0 root          the image without it

GIT_PORT_FILES := $(shell find usr/ports/git -type f ! -name '*.md' | sort)

.PHONY: git
WITH_GIT ?= 1

git: $B/git.stamp
$B/git.stamp: $B/curl.stamp $B/toolchain/usr/.stamp $B/mlibc-port.md5 $(GIT_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/git/build.sh
	@touch $@

# ---- imgtools: what tools/mkimage.py runs, for PrismOS ----------------------
# usr/ports/imgtools builds mke2fs, debugfs, mkfs.fat, mtools and xorriso.  In the dev
# image only.
#
#   make imgtools                 build/imgtools-out, verified

IMGTOOLS_PORT_FILES := $(shell find usr/ports/imgtools -type f ! -name '*.md' | sort) usr/ports/git/cc

.PHONY: imgtools
imgtools: $B/imgtools.stamp
$B/imgtools.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $(IMGTOOLS_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/imgtools/build.sh
	@touch $@

# ---- perl: what OpenSSL's Configure runs, for PrismOS -------------------------
# In the dev image only.  usr/ports/perl/config.sh has the answers Perl's
# Configure gave on PrismOS.
#
#   make perl                     build/perl-out, verified

PERL_PORT_FILES := $(shell find usr/ports/perl -type f ! -name '*.md' | sort) usr/ports/git/cc

.PHONY: perl
perl: $B/perl.stamp
$B/perl.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $(PERL_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/perl/build.sh
	@touch $@

# ---- meson: Meson and Ninja for PrismOS, to build mlibc there ----------------
# In the dev image only.
#
#   make meson                    build/meson-out, verified

.PHONY: meson
meson: $B/meson.stamp
$B/meson.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/cxx.stamp usr/ports/meson/build.sh
	@mkdir -p $(@D)
	sh usr/ports/meson/build.sh
	@touch $@

# ---- openjdk: OpenJDK 17 for PrismOS -----------------------------------------
# On Linux, the JDK that then builds itself on PrismOS (make selfjdktest); it
# takes the X libraries of the packages (make prkgimage).  In no image: a package.
#
#   make openjdk                  build/openjdk/out
#   make jdktools                 build/jdktools-out: autoconf, zip and file
.PHONY: openjdk jdktools
openjdk: $B/toolchain/usr/.stamp
	sh usr/ports/openjdk/build.sh

jdktools: $B/toolchain/usr/.stamp
	sh usr/ports/openjdk/tools.sh

# ---- cmake: CMake for PrismOS, to build LLVM there ---------------------------
# In the dev image only.
#
#   make cmake                    build/cmake-out, verified

.PHONY: cmake
cmake: $B/cmake.stamp
$B/cmake.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $B/cxx.stamp usr/ports/cmake/build.sh usr/ports/cmake/Platform/PrismOS.cmake
	@mkdir -p $(@D)
	sh usr/ports/cmake/build.sh
	@touch $@

# ---- devtools: small tools to build the graphical ports on PrismOS -----------
# In the dev image only.
#
#   make devtools                 build/devtools-out

.PHONY: devtools
devtools: $B/devtools.stamp
$B/devtools.stamp: $(wildcard usr/ports/devtools/*)
	@mkdir -p $(@D)
	sh usr/ports/devtools/build.sh
	@touch $@

# ---- rustc: a cross Rust compiler targeting x86_64-unknown-prismos ----------
# usr/ports/rustc patches Rust 1.100.1 with a new tier-3 target and builds
# std for it on mlibc.  Not part of the image -- see usr/ports/rustc/README.md.
#
#   make rustc        build/rustc-out/bin/rustc (std alone when the compiler
#                     is already built)
#   make rustc-check  compare the libc module with mlibc's headers (seconds)

RUSTC_PORT_FILES := $(shell find usr/ports/rustc -type f | sort)

rustc: $B/rustc.stamp
$B/rustc.stamp: $B/toolchain/usr/.stamp $(RUSTC_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/rustc/build.sh
	@touch $@

.PHONY: rustc rustc-check
rustc-check:
	sh usr/ports/rustc/build.sh stage check

# ---- CPython: cross-built Python interpreter for x86_64-prismos --------------
# usr/ports/cpython cross-builds CPython for x86_64-prismos against the mlibc
# sysroot via prism-cc, producing a stripped static PIE in build/cpython-out/
# python3 under the kernel's 4 MiB whole-file read.  Requires a host Python
# of matching major.minor version (PYTHON_FOR_BUILD, e.g. python3.12).
#
#   make cpython      fetch, build, stage, verify build/cpython-out/python3

CPYTHON_PORT_FILES := $(shell find usr/ports/cpython -type f | sort)

cpython: $B/cpython.stamp
$B/cpython.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $(CPYTHON_PORT_FILES)
	@mkdir -p $(@D)
	sh usr/ports/cpython/build.sh
	@touch $@