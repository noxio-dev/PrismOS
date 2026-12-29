#- Toolchain, paths, QEMU, and build configuration

NAME      := prismos
ifeq ($(origin CC),default)
CC        := gcc
endif
AS        := gcc
LD        := ld
PYTHON    ?= python3
CARGO     ?= cargo
CARGOFLAGS ?=
-include qemu.conf

# PrismOS builds itself: the environment of its ports, and the programs of the
# GLib just built (glib-compile-resources ...), which run here.
ifeq ($(shell uname -s),PrismOS)
include tools/native.env
export $(shell sed -n 's/^\([A-Za-z_]*\)=.*/\1/p' tools/native.env)
export PATH := $(PATH):$(CURDIR)/build/xorg-native/sysroot/usr/bin
endif

QEMU      ?= qemu-system-x86_64
QEMU_RAM  ?= 2048M
QEMU_CPUS ?= 2
QEMU_EXTRA_FLAGS ?=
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
QEMUFLAGS ?= -m $(QEMU_RAM) $(QEMU_AHCI) $(QEMU_DATA) $(QEMU_NET) -smp $(QEMU_CPUS) $(QEMU_EXTRA_FLAGS)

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
CCRES     := $(shell $(CC) -print-file-name=include)
