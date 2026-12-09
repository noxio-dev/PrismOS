#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#

NAME      := prismos
ifeq ($(origin CC),default)
CC        := clang
endif
AS        := gcc
LD        := ld
LLD_LINK  ?= lld-link
PYTHON    ?= python3
CARGO     ?= cargo
CARGOFLAGS ?=
QEMU      ?= qemu-system-x86_64
# QEMU's GTK display cannot confine a grabbed pointer under Wayland: GDK's
# seat grab has no confine_to, so Ctrl+Alt+G leaves the host cursor free to
# leave the window.  SDL2's Wayland backend uses pointer constraints and
# grabs properly, so use it there (GTK stays the default on X11).  Override
# with QEMU_DISPLAY=gtk, sdl or none.
QEMU_DISPLAY ?= $(if $(or $(findstring wayland,$(XDG_SESSION_TYPE)),$(findstring wayland,$(WAYLAND_DISPLAY))),sdl,gtk)
QEMU_DISPLAY_FLAGS = $(if $(filter-out none,$(QEMU_DISPLAY)),-display $(QEMU_DISPLAY))
DATA_IMG  ?= build/data.img
DATA_SIZE ?= 64M
# Both disks sit on one AHCI controller: the boot disk on port 0 (where the
# kernel finds its ext4 root partition P3) and an extra ext4 volume on port 1,
# kept between runs, that the shell can mount on demand.
QEMU_AHCI := -device ahci,id=ahci0
QEMU_DATA := -drive id=data,file=$(DATA_IMG),format=raw,if=none -device ide-hd,drive=data,bus=ahci0.1
# $(call qemu_boot_drive,image) - the bootable disk, AHCI port 0
qemu_boot_drive = -drive id=boot,file=$(1),format=raw,if=none -device ide-hd,drive=boot,bus=ahci0.0
# virtio-net on QEMU's user-mode network (guest 10.0.2.15, gateway 10.0.2.2); the
# kernel driver speaks the legacy interface, hence disable-modern=on.
QEMU_NET := -netdev user,id=net0 -device virtio-net-pci,netdev=net0,disable-modern=on
QEMUFLAGS ?= -m 2048M $(QEMU_AHCI) $(QEMU_DATA) $(QEMU_NET) -smp 2

# NOSYSCHECK=1 skips the syscall-diet checks (verify.sh's disassembly, the slow
# part of building the packages and ports):
#   make run-uefi-kvm NOSYSCHECK=1
# The loader-contract shape checks and the symbol checks still run.  A package
# built this way is not re-verified by a later plain `make` unless its sources
# change -- touch them (or `make clean`) to get the full check back.
ifneq ($(filter-out 0 no false,$(strip $(NOSYSCHECK))),)
export PRISM_SKIP_SYSCALL_CHECK := 1
endif
OVMF_CODE ?= $(firstword $(wildcard \
    /usr/share/OVMF/OVMF_CODE_4M.fd \
    /usr/share/OVMF/OVMF_CODE.fd \
    /usr/share/edk2/ovmf/OVMF_CODE.fd \
    /usr/share/qemu/OVMF_CODE.fd \
    /usr/share/edk2/x64/OVMF_CODE.4m.fd))

OVMF_VARS ?= $(firstword $(wildcard \
    /usr/share/OVMF/OVMF_VARS_4M.fd \
    /usr/share/OVMF/OVMF_VARS.fd \
    /usr/share/edk2/ovmf/OVMF_VARS.fd \
    /usr/share/qemu/OVMF_VARS.fd \
    /usr/share/edk2/x64/OVMF_VARS.4m.fd))

XORRISO     ?= xorriso
MKFS_FAT    ?= mkfs.fat
MCOPY       ?= mcopy
ESPIMG_SIZE ?= 32M

B         := build
CCRES     := $(shell $(CC) -print-resource-dir)/include

COMMON_CFLAGS := -ffreestanding -fno-stack-protector -fno-asynchronous-unwind-tables \
                 -fno-math-errno -mno-red-zone -O2 -g0 -Wall -Wextra \
                 -Wno-unused-parameter -Wno-sign-compare -Wno-missing-field-initializers \
                 -nostdinc -isystem boot/libsa/include -isystem $(CCRES) \
                 -I include -I boot/loader -I contrib/lua
BIOS_CFLAGS := -target x86_64-unknown-none-elf -fno-pic -fno-pie -mcmodel=small \
               $(COMMON_CFLAGS) -I boot/bios -DPRISM_BIOS
EFI_CFLAGS  := -target x86_64-unknown-windows -fshort-wchar -mno-stack-arg-probe \
               $(COMMON_CFLAGS) -I boot/efi -DPRISM_EFI
LUA_FLAGS   := -w -include boot/loader/lua_prism.h

LIBSA_SRCS  := $(addprefix boot/libsa/,string.c stdlib.c printf.c math.c stdio.c setjmp.c)
LOADER_SRCS := $(addprefix boot/loader/,boot.c console.c env.c fsutil.c gfx.c gfx_screen.c picker.c input.c kms.c kms_core.c lua_loader.c main.c term.c serial.c)
LUA_SRCS    := $(wildcard contrib/lua/*.c)
BIOS_SRCS   := boot/bios/bios.c boot/bios/disk.c boot/loader/fat.c boot/loader/ext4.c boot/loader/ps2.c

COMMON_SRCS := $(LIBSA_SRCS) $(LOADER_SRCS) $(LUA_SRCS)

BIOS_OBJS := $(patsubst %.c,$B/bios/%.o,$(COMMON_SRCS) $(BIOS_SRCS)) $B/bios/boot/bios/start.o
EFI_OBJS  := $(patsubst %.c,$B/efi/%.o,$(COMMON_SRCS) boot/loader/ext4.c boot/loader/ps2.c $(wildcard boot/efi/*.c))

# ---- generated graphics headers ------------------------------------------
#
# boot/loader/gfx_{font,cursor,icons}.h are made by tools/mkgfxassets.py from
# the images in boot/assets (and the Inter font, downloaded once into
# .gfx-cache/).  They are checked in, but the rules below rebuild them whenever
# an image or the script is newer, so replacing boot/assets/disk.png or
# terminal.png and running make is enough.  Needs python3 + Pillow; without
# Pillow the checked-in header is kept (with a warning) rather than failing.
GFX_HDRS := boot/loader/gfx_font.h boot/loader/gfx_cursor.h boot/loader/gfx_icons.h
GFXGEN   := tools/mkgfxassets.py

define gfx_regen
	@if ! python3 -c 'import PIL' 2>/dev/null; then \
	    if [ -f $@ ]; then echo "mkgfxassets: Pillow is missing (pip install pillow): keeping the checked-in $@"; touch $@; \
	    else echo "mkgfxassets: Pillow is missing and $@ does not exist (pip install pillow)"; exit 1; fi; \
	else \
	    python3 $(GFXGEN) --only $(1); rc=$$?; \
	    if [ $$rc -eq 3 ] && [ -f $@ ]; then echo "mkgfxassets: no download, keeping the checked-in $@"; touch $@; \
	    elif [ $$rc -ne 0 ]; then exit $$rc; fi; \
	fi
endef

boot/loader/gfx_icons.h:  boot/assets/disk.png boot/assets/terminal.png $(GFXGEN)
	$(call gfx_regen,icons)

boot/loader/gfx_cursor.h: boot/assets/cursors/left_ptr $(GFXGEN)
	$(call gfx_regen,cursor)

boot/loader/gfx_font.h:   $(GFXGEN)
	$(call gfx_regen,font)

# the loader objects rebuild when a header they include changes
LOADER_OBJS_BIOS := $(patsubst %.c,$B/bios/%.o,$(LOADER_SRCS))
LOADER_OBJS_EFI  := $(patsubst %.c,$B/efi/%.o,$(LOADER_SRCS))
$(LOADER_OBJS_BIOS) $(LOADER_OBJS_EFI): $(wildcard boot/loader/*.h) $(GFX_HDRS)

# ---- default target ----------------------------------------------------

.PHONY: all clean run run-uefi run-iso test kernel esp root iso run-kvm run-uefi-kvm data fstest bintest selfhosttest pkgs binutils gccnative busybox busyboxtest nano xorg libdrm pixman cxx cxxprep userland devroot dev bash bashtest mouse_test inputtest gfxtest pickertest
all: $B/$(NAME).img

# ---- compile rules -------------------------------------------------------

$B/bios/contrib/lua/%.o: contrib/lua/%.c boot/loader/lua_prism.h
	@mkdir -p $(@D)
	$(CC) $(BIOS_CFLAGS) $(LUA_FLAGS) -c -o $@ $<

$B/bios/boot/libsa/%.o: boot/libsa/%.c
	@mkdir -p $(@D)
	$(CC) $(BIOS_CFLAGS) -fno-builtin -c -o $@ $<

$B/bios/%.o: %.c
	@mkdir -p $(@D)
	$(CC) $(BIOS_CFLAGS) -c -o $@ $<

$B/bios/boot/bios/start.o: boot/bios/start.S
	@mkdir -p $(@D)
	$(AS) -c -I include -o $@ $<

$B/efi/contrib/lua/%.o: contrib/lua/%.c boot/loader/lua_prism.h
	@mkdir -p $(@D)
	$(CC) $(EFI_CFLAGS) $(LUA_FLAGS) -c -o $@ $<

$B/efi/boot/libsa/%.o: boot/libsa/%.c
	@mkdir -p $(@D)
	$(CC) $(EFI_CFLAGS) -fno-builtin -c -o $@ $<

$B/efi/%.o: %.c
	@mkdir -p $(@D)
	$(CC) $(EFI_CFLAGS) -c -o $@ $<

# ---- BIOS boot chain ---------------------------------------------------------

$B/boot0.bin: boot/boot0/boot0.S boot/boot0/boot0.ld include/prism.inc
	@mkdir -p $(@D)
	$(AS) -c -x assembler-with-cpp -I include -o $B/boot0.o $<
	$(LD) -m elf_x86_64 -nostdlib -static --no-dynamic-linker -z noexecstack --build-id=none -T boot/boot0/boot0.ld -o $@ $B/boot0.o

$B/boot1.bin: boot/boot1/boot1.S boot/boot1/boot1.ld include/prism.inc
	@mkdir -p $(@D)
	$(AS) -c -x assembler-with-cpp -I include -o $B/boot1.o $<
	$(LD) -m elf_x86_64 -nostdlib -static --no-dynamic-linker -z noexecstack --build-id=none -T boot/boot1/boot1.ld -o $@ $B/boot1.o

$B/loader.bin: $(BIOS_OBJS) boot/bios/loader.ld
	$(LD) -m elf_x86_64 -nostdlib -static --no-dynamic-linker -z noexecstack --build-id=none -T boot/bios/loader.ld -o $@ $(BIOS_OBJS)

# ---- UEFI loader -----------------------------------------------------------

$B/loader.efi: $(EFI_OBJS)
	$(LLD_LINK) /subsystem:efi_application /entry:efi_main /nodefaultlib /machine:x64 \
                /base:0x400000 /dynamicbase /opt:ref /out:$@ $(EFI_OBJS)

# ---- kernel ------------------------------------------------------------------

KERNEL_ELF := sys/kern/target/x86_64-unknown-none/release/kernel

kernel: $B/kernel
$B/kernel: FORCE
	@mkdir -p $(@D)
	cd sys/kern && MAKEFLAGS= $(CARGO) build --release $(CARGOFLAGS)
	-$(PYTHON) tools/mksyms.py $(KERNEL_ELF) sys/kern/src/lib/kallsyms_data.rs
	cd sys/kern && MAKEFLAGS= $(CARGO) build --release $(CARGOFLAGS)
	@cmp -s $(KERNEL_ELF) $@ || cp -f $(KERNEL_ELF) $@
FORCE:

# ---- pkgs: the userland packages (pkg/<name>/prism.toml) ---------------------
# A program is a package: a directory under pkg/ with a prism.toml manifest,
# built by tools/prism.py (the ./prism shim).  The mini libc (usr/) is gone --
# mlibc is the only libc -- and the packages are the whole userland: prism
# compiles each one against the mlibc sysroot, links the static PIE the
# kernel's loader expects (the Scrt1 / crti / crtbeginS / libc.a / crtendS /
# crtn sandwich, page-aligned segments so each one gets its own protection,
# W^X, the RELATIVE relocations the loader applies at USER_BASE), runs
# verify.sh's loader-contract checks with the manifest's syscall and symbol
# diet, and stages the stripped binary into build/pkg-out/<name> -- the
# kernel reads whole files (MAX_ELF_FILE is 4 MiB) and the meson debug
# sections buy the loader nothing.
#
#   make pkgs            build every package (tools/prism.py build --all)
#   prism init <name>    scaffold a new one -- the next `make` picks it up,
#                        no wiring anywhere else: the manifest is the program

PKG_DEPS := $(shell find pkg -type f \
	\( -name '*.c' -o -name '*.h' -o -name '*.toml' \) 2>/dev/null)

pkgs: $B/pkgs.stamp
$B/pkgs.stamp: $B/toolchain/usr/.stamp $(PKG_DEPS) tools/prism.py \
			ports/toolchain/verify.sh
	@mkdir -p $(@D)
	$(PYTHON) tools/prism.py build --all
	@touch $@

# ---- phase 4.1: the binutils utilities as PrismOS programs --------------------
# ports/binutils cross-builds ar, ranlib, strip, objdump and nm -- and, since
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
#   make binutils   the seven into build/binutils-out, verified, plus the
#                   inputs of 5.1's proof in build/binutils-out/selfhost
#   make root       installs them into the image's /usr/bin below, the
#                   proof's inputs into /usr/share/prismos/selfhost

BINUTILS_PORT_FILES := $(shell find ports/binutils -type f | sort)

binutils: $B/binutils.stamp
$B/binutils.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $(BINUTILS_PORT_FILES)
	@mkdir -p $(@D)
	sh ports/binutils/build.sh
	@touch $@

# ---- phase 5.2: the native gcc ---------------------------------------------------
# ports/gcc-native cross-builds gcc 14.2.0's compiler proper (cc1, cc1plus,
# collect2 and the gcc / g++ / cpp drivers) for x86_64-prismos, host = target:
# the compiler that runs ON PrismOS and produces PrismOS code.  The runtime
# (libgcc, libstdc++, the crt objects) is not rebuilt: the dev image already
# embeds the cross-built one where the native driver looks.  Dev image only
# (the programs weigh tens of MiB): `make root` is untouched.
#
#   make gccnative   build/gcc-native-out, verified
#   make devroot     merges it into the dev tree (devroot.sh)
#   make devtest     QEMU: gcc / g++ compile, link and run a program on the target

GCCNATIVE_PORT_FILES := $(shell find ports/gcc-native -type f | sort)

gccnative: $B/gcc-native.stamp
$B/gcc-native.stamp: $B/toolchain/usr/.stamp $B/binutils.stamp $B/cxx.stamp $(GCCNATIVE_PORT_FILES)
	@mkdir -p $(@D)
	sh ports/gcc-native/build.sh
	@touch $@

# ---- phase 4.4: the userspace built with the PrismOS toolchain ----------------
# ports/userland cross-builds GNU make, coreutils (one binary, symlinked per
# program), diffutils, findutils and pkg-config for x86_64-prismos, the way
# ports/binutils does (prism-cc driver, static PIEs under the loader's 4 MiB
# cap).  Everything installs in /usr/bin, as on Linux; BusyBox is still built
# whole (`busybox ls` works) but the root rule links an applet only where no
# GNU program already owns the name.
#
#   make userland   build/userland-out, verified
#   make root       installs them into the image below

USERLAND_PORT_FILES := $(shell find ports/userland -type f | sort)

userland: $B/userland.stamp
$B/userland.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $(USERLAND_PORT_FILES)
	@mkdir -p $(@D)
	sh ports/userland/build.sh
	@touch $@

# ---- the bash port: GNU bash 5.3, the real shell ------------------------------
# ports/bash cross-builds bash 5.3 for x86_64-prismos -- readline and
# GNU termcap are part of bash's own tree and are welded in, one static
# PIE under the kernel's 4 MiB whole-file read.  Bash's start-up found
# three mlibc gaps (getresuid / getresgid / gethostname), so the port
# grew them in ports/mlibc rather than patching bash.  The image gets
# /usr/bin/bash and a /etc/termcap entry generated from ports/nano/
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

BASH_PORT_FILES := $(shell find ports/bash -type f | sort)

bash: $B/bash.stamp
$B/bash.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $(BASH_PORT_FILES)
	@mkdir -p $(@D)
	sh ports/bash/build.sh
	@touch $@

bashtest: $B/bash.stamp
	$(PYTHON) tests/bash_test.py $B/bash-out/bash

# ---- phase 3.4: BusyBox and a userspace shell ------------------------------
# ports/busybox cross-builds busybox 1.37.0 (the committed minimal config:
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

BUSYBOX_PORT_FILES := $(shell find ports/busybox -type f | sort)

busybox: $B/busybox.stamp
$B/busybox.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $(BUSYBOX_PORT_FILES)
	@mkdir -p $(@D)
	sh ports/busybox/build.sh
	@touch $@

# ---- phase 4.2: nano, a full-screen editor on the console -------------------
# ports/nano cross-builds GNU nano 9.3 on ncurses 6.6 -- the curses layer
# is part of the port and ships DYNAMIC: ncurses builds both models
# (libncursesw.a for the static twin, the DSO libncursesw.so.6 -- SONAME
# libncursesw.so.6 -- for the image), then nano twice against the port's
# own sysroot, the dynamic PIE for the image (PT_INTERP /lib/ld.so,
# DT_NEEDED libc.so + libncursesw.so.6, BIND_NOW) and a static twin that
# stays out of it (the smoke vehicle prism_emu can run).  Both stripped
# under the kernel's 4 MiB whole-file read -- plus the TERM=prism
# terminfo entry, the host tic compiling ports/nano/prism.src (the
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

NANO_PORT_FILES := $(shell find ports/nano -type f | sort)

# doom's data: the shareware IWAD is not redistributable, so the build
# does not fetch it -- the user drops one in the tree and the root
# target copies it into the image at the directory doom's d_iwad.c
# search starts from (the cwd the port chdir()s to).  A doom1.wad or
# doom.wad at the repo root is picked up automatically; anything else,
# spell it on the make line (make DOOM_WAD=/path/to/doom2.wad root).
# Without one the image still builds and /usr/bin/doom still runs -- it
# exits with the game's own "no IWAD found" report.
DOOM_WAD ?= $(firstword $(wildcard doom1.wad DOOM1.WAD doom.wad))
DOOM_PORT_FILES := $(shell find pkg/doom/src/main.c pkg/doom/prism.toml | sort)

nano: $B/nano.stamp
$B/nano.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $(NANO_PORT_FILES)
	@mkdir -p $(@D)
	sh ports/nano/build.sh
	@touch $@

# ---- phase 4.3: C++ -- libstdc++ with threads, the shared libgcc ---------------
# ports/libstdcxx is the "gcc pass 2": a second gcc build, after mlibc,
# that the bootstrap compiler of ports/toolchain could not be -- it has
# headers to compile against, the posix thread model (mlibc's pthreads,
# phase 4.2), and the shared libgcc.  It installs libgcc_s.so.1 and
# libstdc++.so.6 into the toolchain, then builds /usr/bin/cxxtest (iostream,
# exceptions, std::thread: the roadmap's hello.cpp) as a dynamic PIE and
# verifies the three: the thread model, the ELF shape, every DT_NEEDED
# shipped, and the symbol closure -- a gap in libc.so is named at build
# time, not found at boot.  The triplet patch and the port's own build
# script are dependencies: an edited patch rebuilds the compiler, and this
# stamp follows.  Needs the REAL cross toolchain (`sh
# ports/toolchain/build.sh`) -- not the bootstrap wrappers -- and the
# toolchain's dynamic half (libc.so).
#
#   make cxx         build/cxx-out/{libstdc++.so.6,libgcc_s.so.1,cxxtest},
#                    verified (the long one: a second gcc build)
#   make cxxprep     the host-side self-test of ports/libstdcxx/prep.py (no
#                    toolchain, no network): the anchors of the libstdc++
#                    configure edits, against fixtures
#   make root        installs the three into the image: /usr/bin/cxxtest,
#                    the two libraries beside libc.so in /usr/lib

CXX_PORT_FILES := $(shell find ports/libstdcxx -type f | sort)

cxx: $B/cxx.stamp
$B/cxx.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $(CXX_PORT_FILES) \
		ports/toolchain/patches/gcc-14.2.0-prismos.patch ports/toolchain/verify.sh
	@mkdir -p $(@D)
	sh ports/libstdcxx/build.sh
	@touch $@

cxxprep:
	$(PYTHON) -I ports/libstdcxx/prep.py --selftest

# ---- Xorg, step 1: util-macros, xorgproto, xtrans -----------------------------
# ports/xorg installs the three architecture-independent packages every
# later X port configures against (xorg-macros.m4, the protocol headers,
# the transport sources, and their .pc files) into its own sysroot,
# build/xorg-native/sysroot.  They are built with the host's tools: no
# target compiler is involved, so this stamp does not depend on the
# toolchain, and nothing is installed into the image.
#
#   make xorg         fetch, install into the sysroot, verify

XORG_PORT_FILES := $(shell find ports/xorg -type f | sort)

xorg: $B/xorg.stamp
$B/xorg.stamp: $(XORG_PORT_FILES)
	@mkdir -p $(@D)
	sh ports/xorg/build.sh
	@touch $@

# ---- Xorg, step 2: libdrm ----------------------------------------------------
# ports/libdrm cross-builds libdrm 2.4.124 with meson, core library only (no
# GPU driver), after a patch that takes its `#ifdef __linux__` branches --
# the /sys/dev/char node discovery the kernel's sysfs serves -- for
# __prismos__ too.  The compiler of its cross file is the port's own
# prism-cc driver (x86_64-prismos-gcc does not link by itself).  It
# installs into the same sysroot as ports/xorg, build/xorg-native/sysroot,
# and builds build/libdrm-out/drmtest, the milestone-M3 program; nothing
# goes into the image.  The libdrm tarball is not fetched through the
# network if it is already in build/xorg-src.  The mlibc port checksum is
# a dependency like the other ports': an edited sysdep rebuilds the
# library, and this stamp follows.
#
#   make libdrm       fetch + patch, meson setup / build / install,
#                     verify, build drmtest
#   LIBDRM_LIBRARY=both make libdrm   also builds libdrm.so.2.124.0

LIBDRM_PORT_FILES := $(shell find ports/libdrm -type f | sort)

libdrm: $B/libdrm.stamp
$B/libdrm.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $(LIBDRM_PORT_FILES)
	@mkdir -p $(@D)
	sh ports/libdrm/build.sh
	@touch $@

# ---- Xorg, step 3: pixman ----------------------------------------------------
# ports/pixman cross-builds pixman 0.44.2 with meson (no patch needed on
# x86), through the same prism-cc driver as libdrm.  It installs into the
# same sysroot as ports/xorg, build/xorg-native/sysroot, and builds
# build/pixman-out/pixmantest; nothing goes into the image.  The tarball is
# not fetched through the network if it is already in build/xorg-src.
#
#   make pixman       fetch, meson setup / build / install, verify,
#                     build pixmantest
#   PIXMAN_LIBRARY=both make pixman   also builds libpixman-1.so
#   PIXMAN_SIMD=off make pixman       no mmx / sse2 / ssse3

PIXMAN_PORT_FILES := $(shell find ports/pixman -type f | sort) ports/libdrm/prism-cc

pixman: $B/pixman.stamp
$B/pixman.stamp: $B/toolchain/usr/.stamp $B/mlibc-port.md5 $(PIXMAN_PORT_FILES)
	@mkdir -p $(@D)
	sh ports/pixman/build.sh
	@touch $@

# The applets the image carries as /usr/bin symlinks to busybox: the
# roadmap's own list (3.4.1's ash ls cat echo mkdir rm cp mv + 3.4.4's ps
# mount df grep sed awk tar vi) plus the small utilities a session leans
# on -- `time` among them: its report is the wait4 / rusage pair's proof,
# the new syscall 66 answering with the child's own user / system ticks.
# `sh` is in the list on purpose: busybox's ash owns the name now, what
# every #!/bin/sh and every PATH walk means on this system.
# Then every other applet the config enables (ports/busybox/*.config: all
# that need no syscall or device PrismOS lacks) -- keep the two in step.
BUSYBOX_APPLETS := sh ash ls cat echo printf test [ mkdir rmdir rm cp mv ln \
                   touch chmod readlink pwd true false env sleep uname wc \
                   head tail id whoami basename dirname time ps mount \
                   umount df grep sed awk tar vi loadkmap dumpkmap kbd_mode showkey hostname \
                   clear setsid cttyhack find chown chgrp login su adduser addgroup sync \
                   date which reboot poweroff kill tree \
                   [[ add-shell ar arch ascii base32 base64 bbconfig bunzip2 bzcat bzip2 \
                   cal chpasswd chvt cksum cmp comm cpio crc32 cryptpw cut dd deallocvt \
                   delgroup deluser diff dos2unix dpkg dpkg-deb du ed egrep envdir envuidgid \
                   expand expr factor fgconsole fgrep fold fsync getopt groups gunzip \
                   gzip halt hd hexdump hexedit hostid hush install ipcalc killall \
                   killall5 less link logname lzcat lzma lzop lzopcat makemime man md5sum \
                   mesg mkpasswd mktemp modinfo more mountpoint nl nohup od \
                   openvt passwd paste patch pgrep pidof pipe_progress pkill printenv pstree \
                   pwdx realpath reformime remove-shell reset resize rev rpm rpm2cpio \
                   run-parts scriptreplay seq setuidgid sha1sum sha256sum sha3sum \
                   sha512sum shred shuf sort split start-stop-daemon stat strings stty \
                   sulogin sum tac tee timeout tr ts tsort tty ttysize uncompress \
                   unexpand uniq unix2dos unlink unlzma unlzop unxz unzip usleep uudecode \
                   uuencode watch xargs xxd xz xzcat yes zcat

# ---- mlibc toolchain + sysroot (phase 3.2, steps 3 + 4) ---------------------
# ports/toolchain drives the phase's third and fourth steps: the
# x86_64-prismos cross toolchain (binutils + gcc, patched for the triplet),
# mlibc built with Meson against it -- headers first, then the compiler,
# then the library.  The /bin programs are packages now (pkg/, one
# prism.toml each, built by tools/prism.py), each linked as the static
# PIE the loader expects.
#
#   make mlibc        bootstrap.sh's pipeline into build/toolchain/usr: the
#                     bootstrap wrappers, mlibc's headers + libc.a + the crt
#                     objects in the x86_64-prismos sysroot (fast path; no
#                     toolchain build -- ports/toolchain/build.sh replaces the
#                     wrappers with the real cross tools under the same names)
#   make pkgs         every pkg/<name>/prism.toml package, built + checked
#                     + staged by tools/prism.py; the step-3 proof remains
#                     `bootstrap.sh stage hello`; cube (phase 3.3) is the
#                     kernel's spinning cube as a process -- the framebuffer
#                     pair (fb_info 44 / fb_blit 45) it draws through
#   make hello-dyn the phase's last step: build/usr/bin-mlibc-dyn/hello,
#                     the same program linked dynamically -- PT_INTERP
#                     /lib/ld.so, DT_NEEDED libc.so, BIND_NOW -- against
#                     the sysroot's shared half (build.sh stage dyn,
#                     verified by verify.sh's dyn mode)
#
# MLIBC_SRC points at a prepared mlibc checkout (clone + ports/mlibc applied);
# bootstrap.sh clones and patches one into build/mlibc when absent.

MLIBC_SRC ?= build/mlibc
TOOLCHAIN  := $B/toolchain/usr
SYSROOT    := $(TOOLCHAIN)/x86_64-prismos

.PHONY: mlibc pkgs hello-dyn dltest bintest
mlibc: $B/toolchain/usr/.stamp

# Any change under ports/mlibc -- the sysdeps tree, not just the
# registration patch -- reaches the build on the next make: the port's
# checksum is a stamp dependency, so an edited sysdep rebuilds the
# library without the manual `rm -rf build/mlibc`.
MLIBC_PORT_FILES := $(shell find ports/mlibc -type f | sort)
$B/mlibc-port.md5: $(MLIBC_PORT_FILES)
	@mkdir -p $(@D)
	@md5sum $(MLIBC_PORT_FILES) > $@.new
	@cmp -s $@.new $@ || mv $@.new $@
	@rm -f $@.new

$B/toolchain/usr/.stamp: ports/toolchain/bootstrap.sh ports/toolchain/cross.txt $B/mlibc-port.md5
	@mkdir -p $(@D)
	sh ports/toolchain/bootstrap.sh --mlibc $(MLIBC_SRC) --prefix $(abspath $(TOOLCHAIN))
	@touch $@

# The dynamic half (phase 3.2's last step): the same hello, linked
# against the sysroot's libc.so with PT_INTERP /lib/ld.so -- the kernel's
# ELF loader maps the interpreter at USER_INTERP_BASE and starts it with
# AT_BASE / AT_PHDR / AT_PHNUM / AT_ENTRY, and ld.so maps libc.so with
# file mmap.  build.sh's dyn stage builds it (and the dynlib stage
# before it, the mlibc rebuild with -Ddefault_library=both that puts
# libc.so + ld.so in the sysroot); verify.sh's dyn mode checks the
# whole chain.
HELLO_DYN := $B/usr/bin-mlibc-dyn/hello

hello-dyn: $(HELLO_DYN)

$(HELLO_DYN): pkg/hello/src/hello.c pkg/include/prism_raw.h \
		ports/toolchain/build.sh ports/toolchain/verify.sh \
		$B/toolchain/usr/.stamp
	@mkdir -p $(@D)
	sh ports/toolchain/build.sh stage dyn
	sh ports/toolchain/verify.sh $@ $(SYSROOT) dyn

# dlopen / dlsym from ring 3 (docs/XORG.md, 3.2): /usr/bin/dltest, a
# dynamic PIE that dlopen()s /usr/lib/libdlplug.so -- a plug-in shaped
# like an Xorg module (constructor, data, imports from libc and from the
# host).  mlibc's rtld provides the machinery; build.sh's dl stage builds
# the pair and checks the ELF shape the run depends on; `dltest` in the
# guest prints "dltest: N/N checks passed" (boot_test.py runs it).
DLTEST     := $B/usr/bin-mlibc-dyn/dltest
DLPLUG_SO  := $B/usr/bin-mlibc-dyn/libdlplug.so

dltest: $(DLTEST)

$(DLTEST): ports/toolchain/dltest/dltest.c ports/toolchain/dltest/dlplug.c \
		ports/toolchain/build.sh $(HELLO_DYN)
	@mkdir -p $(@D)
	sh ports/toolchain/build.sh stage dl

# The stage builds the plug-in with the host program: one recipe, two files.
$(DLPLUG_SO): $(DLTEST)

# ---- P1 (ESP) and P3 (ext4 root) trees -------------------------------------------

# P1: minimal FAT ESP - only the UEFI stub the firmware launches.
esp: $B/esp.stamp
$B/esp.stamp: $B/loader.efi
	rm -rf $B/esp
	mkdir -p $B/esp/EFI/BOOT
	cp $B/loader.efi $B/esp/EFI/BOOT/BOOTX64.EFI
	touch $@

# P3: ext4 root, read by the loader (boot tree) and the kernel (root fs).
root: $B/root.stamp
# The root tree is usr-merged (phase 3.3): the binaries live in /usr/bin
# -- the packages (tools/prism.py installs them, stripped from
# build/pkg-out, at each manifest's [install] path) plus the dynamic
# proof hello-dyn and the not-an-ELF sample -- and the shared half in
# /usr/lib: ld.so (the interpreter the kernel's PT_INTERP handling loads
# at USER_INTERP_BASE) and libc.so (the library ld.so maps with file
# mmap).  The root carries the four /usr-merge symlinks -- bin and sbin
# -> usr/bin, lib and lib64 -> usr/lib -- and the kernel's path walk
# follows symlinks end to end, so the /bin/<prog> of `exec` and the
# /lib/ld.so of PT_INTERP change nothing but their spelling.  /tmp is
# here as well: the tmpfs the kernel mounts on it at boot needs an
# existing directory (1777, the classic /tmp).  Stripped: the kernel
# reads whole files (MAX_ELF_FILE is 4 MiB) and the debug sections buy
# it nothing.
ROOTFS_FILES := $(shell find rootfs -type f | sort)
# The root state records the WAD spell-out: a 1995-vintage IWAD (the
# zip carries its own date) reads older than this stamp, so a first
# `make DOOM_WAD=...` would otherwise look up to date without ever
# copying.  The file holds the last value; a change re-runs the root.
$B/root.wad: FORCE
	@echo '$(DOOM_WAD)' > $@.new; cmp -s $@.new $@ || mv $@.new $@; rm -f $@.new
.PHONY: FORCE
FORCE:

$B/root.stamp: $B/kernel $(wildcard boot/lua/*.lua) $(wildcard boot/conf/*) \
	$(HELLO_DYN) $(DLTEST) $(DLPLUG_SO) $B/pkgs.stamp $B/binutils.stamp $B/busybox.stamp $B/nano.stamp $B/cxx.stamp $B/userland.stamp $B/bash.stamp $B/gcc-native.stamp \
	$(DOOM_WAD) $B/root.wad $(ROOTFS_FILES)
	rm -rf $B/root
	mkdir -p $B/root/boot/lua $B/root/boot/defaults $B/root/boot/kernel \
                 $B/root/dev $B/root/etc $B/root/proc $B/root/sys $B/root/tmp \
                 $B/root/usr/bin $B/root/usr/lib
	chmod 1777 $B/root/tmp
	# The hand-edited files live in rootfs/ and are copied verbatim, before
	# the packages land on top: /etc/passwd + group (the identity lookups a
	# libc's getpwnam serves, root only), the motd, the profile a login ash
	# reads (the PATH walks the usr-merge first, the prompt is the session's
	# own spelling), /etc/rc (the start-up script init runs) and the notelf
	# sample.  /proc is created above: the procfs the kernel mounts on it
	# needs the directory.  rootfs/README.md documents the directory and
	# stays out of the image.
	cp -a rootfs/. $B/root/
	rm -f $B/root/README.md
	cp boot/lua/*.lua $B/root/boot/lua/
	cp boot/conf/defaults-loader.conf $B/root/boot/defaults/loader.conf
	cp boot/conf/loader.conf $B/root/boot/loader.conf
	cp $B/kernel $B/root/boot/kernel/kernel
	$(PYTHON) tools/prism.py install --all --dest $B/root
	cp $(HELLO_DYN) $B/root/usr/bin/hello-dyn
	# dlopen proof: the host program and the plug-in it loads by path
	# (/usr/lib is where the rtld's default search path looks, too).
	cp $(DLTEST) $B/root/usr/bin/dltest
	cp $(DLPLUG_SO) $B/root/usr/lib/libdlplug.so
	# Phase 4.1: the binutils utilities, cross-built for x86_64-prismos --
	# the first tools the target itself owns, the seed of phase 5's
	# self-hosting.  Phase 5.1 adds `as` and `ld`: with them the target
	# assembles and links a program itself (tests/selfhost_test.py).
	# Stripped already: the cross strip did it at staging.
	cp $B/binutils-out/ar $B/binutils-out/ranlib $B/binutils-out/nm \
	   $B/binutils-out/objdump $B/binutils-out/strip \
	   $B/binutils-out/as $B/binutils-out/ld $B/root/usr/bin/
	# Phase 5.1: the proof's inputs (an assembly source, a libc-linked object)
	mkdir -p $B/root/usr/share/prismos/selfhost
	cp $B/binutils-out/selfhost/* $B/root/usr/share/prismos/selfhost/
	# Phase 4.4: the build tools, straight into /usr/bin like on Linux: make,
	# pkg-config, the GNU diffutils / findutils, and coreutils as one binary
	# + a symlink per program.  They land BEFORE the busybox links below,
	# which skip every name already taken.
	cp $B/userland-out/make $B/userland-out/pkg-config $B/root/usr/bin/
	cp $B/userland-out/gnu/* $B/root/usr/bin/
	for a in $$(cat $B/userland-out/coreutils.list); do \
		ln -sf coreutils $B/root/usr/bin/$$a; \
	done
	# Phase 3.4: busybox, one static PIE, and the applets as symlinks --
	# `sh` among them, the name ash owns now (pkg/sh stays as the
	# /usr/bin/minish test rig).  argv[0] is the whole dispatch: a
	# symlink called `ls` runs ls, one called `sh` runs ash.
	cp $B/busybox-out/busybox $B/root/usr/bin/busybox
	for a in $(BUSYBOX_APPLETS); do \
		[ -e $B/root/usr/bin/$$a ] || ln -s busybox $B/root/usr/bin/$$a; \
	done
	# Phase 4.2: nano on ncurses, the image's full-screen editor -- a
	# dynamic PIE: the curses layer travels with it as /usr/lib/
	# libncursesw.so.6, the image's first own DSO beside ld.so and
	# libc.so (the rtld's default paths look there), its file name
	# exactly the SONAME its DT_NEEDED record says.  The terminfo entry
	# (TERM=prism) travels beside it: ncurses looks the console up in
	# /usr/share/terminfo/<letter>/<name>.
	# Phase 4.3: C++.  cxxtest is a dynamic PIE needing three DSOs, all
	# in /usr/lib where the rtld's default paths look -- each file named
	# exactly the SONAME its DT_NEEDED record says: libstdc++.so.6 (the
	# C++ runtime, threads included), libgcc_s.so.1 (the ONE unwinder,
	# shared by the program and libstdc++ so exceptions cross them) and
	# libc.so beside them already.
	cp $B/cxx-out/cxxtest $B/root/usr/bin/cxxtest
	cp $B/cxx-out/libstdc++.so.6 $B/cxx-out/libgcc_s.so.1 $B/cxx-out/libm.so $B/root/usr/lib/
	cp $B/nano-out/nano $B/root/usr/bin/nano
	cp $B/nano-out/libncursesw.so.6 $B/root/usr/lib/libncursesw.so.6
	mkdir -p $B/root/usr/share/terminfo/p
	cp $B/nano-out/terminfo/p/prism $B/root/usr/share/terminfo/p/prism
	# The bash port: the real shell in /usr/bin/bash (the login shell
	# stays ash, /usr/bin/sh), and the termcap database its bundled
	# readline / termcap link reads for the prism console.
	cp $B/bash-out/bash $B/root/usr/bin/bash
	cp $B/bash-out/termcap $B/root/etc/termcap

	# Phase 5.2: native GCC compiler, drivers, libraries and headers.
	mkdir -p $B/root/usr
	cp -a $B/gcc-native-out/usr/. $B/root/usr/

	# doom: the game lands in /usr/bin through pkg/doom's manifest; its
	# data does not ride in the package -- the shareware IWAD is the
	# user's to supply (see DOOM_WAD above).  The port chdir()s to the
	# directory the copy lands in, which is where d_iwad.c's search
	# starts, and where the game's own saves land beside it.
	mkdir -p $B/root/usr/share/games/doom
	if [ -n "$(DOOM_WAD)" ]; then \
		cp "$(DOOM_WAD)" $B/root/usr/share/games/doom/doom1.wad; \
		echo "  doom   $(DOOM_WAD) -> /usr/share/games/doom/doom1.wad"; \
	else \
		echo "  doom   no IWAD in the tree: /usr/bin/doom runs without data"; \
		echo "         (drop doom1.wad here, or make DOOM_WAD=... root)"; \
	fi
	chmod 755 $B/root/usr/bin/* $B/root/usr/lib/libncursesw.so.6
	$(TOOLCHAIN)/bin/x86_64-prismos-strip --strip-all \
		-o $B/root/usr/lib/ld.so $(SYSROOT)/usr/lib/ld.so
	$(TOOLCHAIN)/bin/x86_64-prismos-strip --strip-all \
		-o $B/root/usr/lib/libc.so $(SYSROOT)/usr/lib/libc.so
	chmod 755 $B/root/usr/lib/ld.so $B/root/usr/lib/libc.so
	ln -s usr/bin $B/root/bin
	ln -s usr/sbin $B/root/sbin
	ln -s usr/lib $B/root/lib
	ln -s usr/lib $B/root/lib64
	touch $@

$B/$(NAME).img: $B/boot0.bin $B/boot1.bin $B/loader.bin $B/esp.stamp $B/root.stamp tools/mkimage.py include/prism.inc
	$(PYTHON) tools/mkimage.py --boot0 $B/boot0.bin --boot1 $B/boot1.bin \
                --loader $B/loader.bin --esp-dir $B/esp --root-dir $B/root -o $@

# ---- phase 4.5: the "dev" image -- the sysroot embedded in the boot image -------
# The normal image carries programs; the dev image also carries what builds
# them: mlibc's headers in /usr/include, libstdc++'s in /usr/include/c++, the
# static libc + the crt sandwich in /usr/lib, libgcc and crtbegin/crtend in
# /usr/lib/gcc/x86_64-prismos/<ver>, so that on the target the sysroot is
# simply "/" -- what a native gcc (phase 5.2) is configured with.  It is a
# separate image on purpose: the sysroot is tens of MiB the everyday image
# does not need, and its root partition is DEV_ROOT_SIZE instead of 96.
#
#   make devroot   build/root-dev, the root tree plus the sysroot (verified)
#   make dev       build/prismos-dev.img, boot it with `make run-dev`
#   make devtest   QEMU: the embedded sysroot is there and complete

DEV_ROOT_SIZE ?= 512
DEVROOT_SCRIPT := ports/toolchain/devroot.sh

devroot: $B/root-dev.stamp
$B/root-dev.stamp: $B/root.stamp $B/cxx.stamp $B/gcc-native.stamp $(DEVROOT_SCRIPT)
	sh $(DEVROOT_SCRIPT) $(abspath $(TOOLCHAIN)) $(abspath $B/root) $(abspath $B/root-dev) $(abspath $B/gcc-native-out)
	touch $@

dev: $B/$(NAME)-dev.img
$B/$(NAME)-dev.img: $B/boot0.bin $B/boot1.bin $B/loader.bin $B/esp.stamp $B/root-dev.stamp tools/mkimage.py include/prism.inc
	$(PYTHON) tools/mkimage.py --boot0 $B/boot0.bin --boot1 $B/boot1.bin \
	        --loader $B/loader.bin --esp-dir $B/esp --root-dir $B/root-dev \
	        --root-size $(DEV_ROOT_SIZE) -o $@

run-dev: $B/$(NAME)-dev.img $(DATA_IMG)
	$(QEMU) $(QEMUFLAGS) $(QEMU_DISPLAY_FLAGS) $(call qemu_boot_drive,$<) -serial stdio

run-dev-kvm: $B/$(NAME)-dev.img $(DATA_IMG)
	$(QEMU) $(QEMUFLAGS) $(QEMU_DISPLAY_FLAGS) -enable-kvm $(call qemu_boot_drive,$<) -serial stdio
	
devtest: $B/$(NAME)-dev.img
	$(PYTHON) -u tests/dev_test.py $< "$(QEMU)"

.PHONY: run-dev devtest

# ---- ext4 data disk (AHCI port 1) -----------------------------------------------
# Created once and kept between runs (so what you write in the shell survives);
# `make clean` or `rm build/data.img` starts over.  The kernel root is P3 of
# the boot disk; this one is mounted from the shell (mount disk1 /mnt).

data: $(DATA_IMG)
$(DATA_IMG):
	@mkdir -p $(@D) $(@D)/datatree
	printf 'Hello from the PrismOS ext4 data disk.\n' > $(@D)/datatree/hello.txt
	truncate -s $(DATA_SIZE) $@
	mke2fs -q -F -t ext4 -L PRISMDATA -d $(@D)/datatree $@

# ---- run / test -----------------------------------------------------------------

run: $B/$(NAME).img $(DATA_IMG)
	$(QEMU) $(QEMUFLAGS) $(QEMU_DISPLAY_FLAGS) $(call qemu_boot_drive,$<) -serial stdio

run-uefi: $B/$(NAME).img $(DATA_IMG)
	@test -n "$(OVMF_CODE)" || { echo "OVMF not found: set OVMF_CODE and OVMF_VARS"; exit 1; }
	cp -f $(OVMF_VARS) $B/OVMF_VARS.fd
	$(QEMU) $(QEMUFLAGS) $(QEMU_DISPLAY_FLAGS) \
                -drive if=pflash,format=raw,readonly=on,file=$(OVMF_CODE) \
                -drive if=pflash,format=raw,file=$B/OVMF_VARS.fd \
                $(call qemu_boot_drive,$<) -serial stdio

# KVM : BIOS
run-kvm: $B/$(NAME).img $(DATA_IMG)
	@test -e /dev/kvm || { echo "KVM unavailable: /dev/kvm not found"; exit 1; }
	$(QEMU) -enable-kvm $(QEMUFLAGS) $(QEMU_DISPLAY_FLAGS) \
                $(call qemu_boot_drive,$<) \
                -serial stdio

# KVM : UEFI
run-uefi-kvm: $B/$(NAME).img $(DATA_IMG)
	@test -e /dev/kvm || { echo "KVM unavailable: /dev/kvm not found"; exit 1; }
	@test -n "$(OVMF_CODE)" || { echo "OVMF not found: set OVMF_CODE and OVMF_VARS"; exit 1; }
	@test -f "$(OVMF_CODE)" || { echo "OVMF_CODE file not found: $(OVMF_CODE)"; exit 1; }
	@test -f "$(OVMF_VARS)" || { echo "OVMF_VARS file not found: $(OVMF_VARS)"; exit 1; }
	cp -f $(OVMF_VARS) $B/OVMF_VARS_KVM.fd
	$(QEMU) -enable-kvm $(QEMUFLAGS) $(QEMU_DISPLAY_FLAGS) \
                -drive if=pflash,format=raw,readonly=on,file=$(OVMF_CODE) \
                -drive if=pflash,format=raw,file=$B/OVMF_VARS_KVM.fd \
                $(call qemu_boot_drive,$<) \
                -serial stdio

# ---- ISO --------------------------------------------------------------------

iso: build/prismos.iso

build/isoesp.stamp: build/loader.efi build/kernel
	rm -rf build/iso-esp
	mkdir -p build/iso-esp/EFI/BOOT \
		build/iso-esp/boot/lua \
		build/iso-esp/boot/defaults \
		build/iso-esp/boot/kernel

	cp build/loader.efi build/iso-esp/EFI/BOOT/BOOTX64.EFI
	cp boot/lua/*.lua build/iso-esp/boot/lua/
	cp boot/conf/defaults-loader.conf build/iso-esp/boot/defaults/
	cp boot/conf/loader.conf build/iso-esp/boot/
	cp build/kernel build/iso-esp/boot/kernel/

	touch $@

build/esp.img: build/isoesp.stamp
	rm -f $@
	truncate -s $(ESPIMG_SIZE) $@
	$(MKFS_FAT) -n PRISMESP $@
	$(MCOPY) -s -i $@ build/iso-esp/* ::/

build/prismos.iso: build/esp.img build/root.img build/data.img
	rm -rf build/iso
	mkdir -p build/iso

	cp build/esp.img build/iso/esp.img
	cp build/root.img build/iso/root.img
	cp build/data.img build/iso/data.img

	$(XORRISO) -as mkisofs -quiet \
		-V PRISMOS \
		-J -joliet-long -rational-rock \
		-e esp.img -no-emul-boot -isohybrid-gpt-basdat \
		-o $@ build/iso

build/root.img: build/prismos.img
	mkdir -p build
	@LOOP=$$(sudo losetup --find --show --partscan $<); \
	sudo dd if=$${LOOP}p3 of=$@ bs=4M status=progress; \
	sudo losetup -d $$LOOP

run-iso: build/prismos.iso
	test -f "$(OVMF_CODE)"
	cp "$(OVMF_VARS)" build/OVMF_VARS.iso.fd
	$(QEMU) $(QEMU_DISPLAY_FLAGS) \
		-machine q35 \
		-m 512M \
		-drive if=pflash,format=raw,readonly=on,file="$(OVMF_CODE)" \
		-drive if=pflash,format=raw,file=build/OVMF_VARS.iso.fd \
		-cdrom build/prismos.iso \
		-serial stdio

test: $B/$(NAME).img
	$(PYTHON) -u tests/boot_test.py $< "$(QEMU)" "$(OVMF_CODE)" "$(OVMF_VARS)"

# VFS + ext4 against real images, checked with e2fsck (no QEMU needed).
fstest:
	$(PYTHON) tests/fs_test.py

# The binutils port (phase 4.1), judged by the host's own binutils: the
# five utilities run under prism_emu -- archives and stripped objects
# byte for byte, nm listings and objdump disassembly text for text (no
# QEMU needed either).
bintest:
	$(PYTHON) tests/binutils_test.py

# Phase 5.1, native binutils: `as` and `ld` (cross-built for PrismOS) run
# under prism_emu to assemble and link a program, judged by the host's own
# as / ld; the linked program then runs under the emulator.  The libc half
# of the proof is `make devtest`'s (QEMU, the real sysroot layout).
selfhosttest:
	$(PYTHON) tests/selfhost_test.py

# The busybox port (phase 3.4), judged by a host busybox of the same
# tarball and the same committed config: the single-process applets run
# under prism_emu -- text for text, files byte for byte, archives byte
# for byte, the mounts listed text for text (the shell itself is QEMU's:
# fork stays ENOSYS under the emulator by design).
busyboxtest:
	$(PYTHON) tests/busybox_test.py

clean:
	rm -rf $B sys/kern/target pkg/*/build

# Host-side tests of the loader's boot-time KMS (no QEMU needed): the policy,
# EDID and mode-table code run unchanged against a fake firmware (under ASan +
# UBSan), and the Rust mirror of the display hand-off is checked against the
# layout the C header pins.
HOSTCC ?= cc
.PHONY: kmstest
kmstest:
	@mkdir -p $(B)
	$(HOSTCC) -std=gnu11 -Wall -Wextra -g -fsanitize=address,undefined -I include -I boot/loader \
	    tests/kms_host.c boot/loader/kms_core.c boot/loader/kms.c -o $(B)/kms_host
	$(B)/kms_host
	rustc --edition 2021 --test tests/boot_display_host.rs -o $(B)/boot_display_host
	$(B)/boot_display_host --test-threads=1

# Host-side tests of the loader's input layer (no QEMU needed): input.c and
# ps2.c are built unchanged (tests/input_host.c includes them with a fake
# platform.h): the PS/2 mouse bring-up and packet decoder against a simulated
# i8042, the unified layer against scripted keys and packets -- both under
# ASan + UBSan.
.PHONY: inputtest
inputtest:
	@mkdir -p $(B)
	$(HOSTCC) -std=gnu11 -Wall -Wextra -g -fsanitize=address,undefined -I include -I boot/loader \
	    tests/input_host.c -o $(B)/input_host
	$(B)/input_host

# Host-side tests of the loader's drawing layer (no QEMU needed): gfx.c is
# built unchanged and drawn on a plain memory buffer, under ASan + UBSan.
.PHONY: gfxtest
gfxtest: $(GFX_HDRS)
	@mkdir -p $(B)
	$(HOSTCC) -std=gnu11 -Wall -Wextra -g -fsanitize=address,undefined -I include -I boot/loader \
	    tests/gfx_host.c -o $(B)/gfx_host
	$(B)/gfx_host

# Host-side tests of the graphical boot picker (picker.c over gfx.c).  Set
# PICKER_PPM_DIR=somedir to also get the rendered screens as .ppm files.
.PHONY: pickertest
pickertest: $(GFX_HDRS)
	@mkdir -p $(B)
	$(HOSTCC) -std=gnu11 -Wall -Wextra -g -fsanitize=address,undefined -I include -I boot/loader \
	    tests/picker_host.c -o $(B)/picker_host
	$(B)/picker_host

# The loader's mouse + keyboard, driven through QEMU's monitor: mouse_move
# / mouse_button move the pointer over the menu (the serial console mirrors
# what it draws), a click runs the entry under it, sendkey proves the BIOS
# keyboard still works beside the polled i8042 aux port.
.PHONY: mouse_test
mouse_test: $B/$(NAME).img $(DATA_IMG)
	$(PYTHON) -u tests/mouse_test.py $< "$(QEMU)"

# Host-side test of the keyboard decoder (no QEMU needed).
.PHONY: keytest
keytest:
	rustc --edition 2021 --test tests/keymap_host.rs -o $(B)/keymap_host
	$(B)/keymap_host --test-threads=1

# Host-side tests of the AF_UNIX state machine (no QEMU needed): the byte
# channels, EOF / EPIPE, SCM_RIGHTS batches, the accept queue.
.PHONY: unixtest
unixtest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/unix_host.rs -o $(B)/unix_host
	$(B)/unix_host --test-threads=1

# Host-side tests of the epoll interest list (no QEMU needed): level / edge /
# oneshot, entry keys, dead targets, fair scanning.
# Host-side tests of the network protocol core (no QEMU needed): checksums,
# Ethernet / ARP / IPv4 / ICMP / UDP, the stack's ARP and echo behaviour.
.PHONY: nettest
nettest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/net_host.rs -o $(B)/net_host
	$(B)/net_host --test-threads=1

.PHONY: epolltest
epolltest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/epoll_host.rs -o $(B)/epoll_host
	$(B)/epoll_host --test-threads=1

# Host-side tests of the resource-limit table (no QEMU needed): defaults, the
# setrlimit(2) rules, the descriptor-table ceiling.
.PHONY: rlimittest
rlimittest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/rlimit_host.rs -o $(B)/rlimit_host
	$(B)/rlimit_host --test-threads=1

# Host-side tests of the eventfd counter (no QEMU needed): read / write /
# semaphore mode / readiness / overflow.
.PHONY: eventfdtest
eventfdtest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/eventfd_host.rs -o $(B)/eventfd_host
	$(B)/eventfd_host --test-threads=1

# Host-side tests of the timerfd state machine (no QEMU needed): clock ids,
# timespec checks, one-shot / periodic expiry, absolute and relative arming.
.PHONY: timerfdtest
timerfdtest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/timerfd_host.rs -o $(B)/timerfd_host
	$(B)/timerfd_host --test-threads=1

# Host-side tests of the signalfd rules (no QEMU needed): mask normalisation,
# which pending signal a read takes, the 128-byte record layout.
.PHONY: signalfdtest
signalfdtest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/signalfd_host.rs -o $(B)/signalfd_host
	$(B)/signalfd_host --test-threads=1

# Host-side tests of System V shared memory (no QEMU needed): shmget keys and
# flags, permissions, attach counting, deferred IPC_RMID, shmid64_ds layout.
.PHONY: shmsysvtest
shmsysvtest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/shm_sysv_host.rs -o $(B)/shm_sysv_host
	$(B)/shm_sysv_host --test-threads=1

.PHONY: sigiotest
sigiotest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/sigio_host.rs -o $(B)/sigio_host
	$(B)/sigio_host --test-threads=1

# Host-side tests of the thread-group logic (clone flags, thread exit, signal target).
.PHONY: threadtest
threadtest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/thread_host.rs -o $(B)/thread_host
	$(B)/thread_host --test-threads=1

# Host-side tests of the open(2) flags gnulib's fts needs (O_PATH / O_SEARCH,
# O_NOFOLLOW, the no-op O_NOCTTY...) against the real VFS on a tmpfs (phase
# 4.4: GNU find died on EINVAL without them; no QEMU needed).
.PHONY: openflagstest
openflagstest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/open_flags_host.rs -o $(B)/open_flags_host
	$(B)/open_flags_host --test-threads=1

# Host-side tests of the terminal window size logic behind TIOCGWINSZ /
# TIOCSWINSZ (phase 4.4: bash's tcsetwinsize; no QEMU needed).
.PHONY: winsizetest
winsizetest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/winsize_host.rs -o $(B)/winsize_host
	$(B)/winsize_host --test-threads=1

# Host-side tests of the DRM/KMS ABI and driver (no QEMU needed).
.PHONY: drmtest
drmtest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/drm_host.rs -o $(B)/drm_host
	$(B)/drm_host --test-threads=1
	rustc --edition 2021 --test tests/drm_kms_host.rs -o $(B)/drm_kms_host
	$(B)/drm_kms_host --test-threads=1
	rustc --edition 2021 --test tests/input_vt_host.rs -o $(B)/input_vt_host
	$(B)/input_vt_host --test-threads=1
	rustc --edition 2021 --test tests/random_host.rs -o $(B)/random_host
	$(B)/random_host --test-threads=1
	rustc --edition 2021 --test tests/perm_host.rs -o $(B)/perm_host
	$(B)/perm_host --test-threads=1

# Host-side test of the Linux / PrismOS executable classifier (no QEMU needed).
.PHONY: abitest
abitest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/abi_host.rs -o $(B)/abi_host
	$(B)/abi_host --test-threads=1

# Host-side test of the Linux layer's ELF loader (linux/fs/binfmt_elf), no QEMU needed.
.PHONY: linuxelftest
linuxelftest:
	mkdir -p $(B)
	rustc --edition 2021 --test tests/linux_elf_host.rs -o $(B)/linux_elf_host
	$(B)/linux_elf_host --test-threads=1