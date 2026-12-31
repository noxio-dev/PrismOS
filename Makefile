#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# Top-level PrismOS build system.
# Modularized into mk/*.mk (inspired by BSD share/mk and Linux Kbuild).

include mk/config.mk

.PHONY: all help
all: $B/$(NAME).img

include mk/kernel.mk
include mk/arm64.mk
include mk/boot.mk
include mk/pkgs.mk
include mk/ports.mk
include mk/modules.mk
include mk/image.mk
include mk/run.mk
include mk/tests.mk

help:
	@echo "PrismOS Build System"
	@echo ""
	@echo "Kernel Configuration (Linux Kconfig / BSD KERNCONF style):"
	@echo "  make menuconfig              Interactive TUI kernel configurator"
	@echo "  make defconfig               Reset .config to GENERIC defaults"
	@echo "  make config KERNCONF=<name>  Load preset from sys/kern/conf/<name> (GENERIC, MINIMAL, DEBUG)"
	@echo "  make oldconfig               Update .config with new options from sys/kern/Kconfig"
	@echo "  make savedefconfig           Save minimal defconfig from current .config"
	@echo "  make kernelconfig            Show active kernel configuration"
	@echo ""
	@echo "Build Targets:"
	@echo "  make                         Build full bootable disk image ($(B)/$(NAME).img)"
	@echo "  make kernel                  Build the PrismOS kernel ($(B)/kernel)"
	@echo "  make kernel-arm64            Build the ARM64 kernel for QEMU virt / Pi 5"
	@echo "  make pi5-image               Build a Raspberry Pi 5 FAT boot image (PI5_BOOT_FILES=...)"
	@echo "  make pi5-qemu                Build the Pi 5 image, then test on QEMU virt / Cortex-A76"
	@echo "  make modules                 Build the kernel modules (sys/modules/)"
	@echo "  make pkgs                    Build userland packages (pkg/)"
	@echo "  make esp / root / iso        Build ESP, ext4 root, or bootable ISO"
	@echo "  make dev                     Build developer image with embedded sysroot"
	@echo "  make prkgs [FROM=build/selfbase]  Build tools as .prkg packages"
	@echo "  make clean                   Remove build artifacts"
	@echo ""
	@echo "Run Targets:"
	@echo "  make run / run-uefi          Boot in QEMU (BIOS / UEFI)"
	@echo "  make run-arm64-qemu          Boot the ARM64 kernel on QEMU virt (not a Pi 5 emulator)"
	@echo "  make run-kvm / run-uefi-kvm  Boot in QEMU with KVM"
	@echo "  make run-iso                 Boot the ISO image in QEMU"
	@echo ""
	@echo "Tests:"
	@echo "  make loadertest              The boot loader alone, BIOS and UEFI (seconds)"
	@echo "  make test / fstest / bintest / selfhosttest / busyboxtest / bashtest / prkgtest"
