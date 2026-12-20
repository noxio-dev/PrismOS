# ARM64 / Raspberry Pi 5 build and QEMU bring-up.
# QEMU does not emulate BCM2712: the Pi image is for Raspberry Pi firmware,
# while the QEMU target runs the same kernel on the generic virt machine.

ARM64_TARGET ?= aarch64-unknown-none-softfloat
ARM64_KERNEL := sys/kern/target/$(ARM64_TARGET)/release/kernel
ARM64_OBJCOPY ?= aarch64-linux-gnu-objcopy
PI5_BOOT_FILES ?= /boot/firmware
PI5_IMAGE ?= $(B)/prismos-pi5.img
PI5_IMAGE_SIZE ?= 512M
PI5_CMDLINE ?= -v

.PHONY: kernel-arm64 pi5-image run-arm64-qemu pi5 pi5-qemu

kernel-arm64:
	cd sys/kern && MAKEFLAGS= $(CARGO) build --release --target $(ARM64_TARGET) $(CARGOFLAGS)

pi5-image: $(PI5_IMAGE)

$(PI5_IMAGE): kernel-arm64 tools/mkpi5image.sh
	@test -d "$(PI5_BOOT_FILES)" || { echo "Raspberry Pi boot files not found: $(PI5_BOOT_FILES) (set PI5_BOOT_FILES)"; exit 1; }
	@test -f "$(PI5_BOOT_FILES)/start4.elf" || { echo "start4.elf missing from PI5_BOOT_FILES"; exit 1; }
	@mkdir -p $(@D)
	tools/mkpi5image.sh "$(PI5_BOOT_FILES)" "$(ARM64_KERNEL)" "$@" "$(PI5_IMAGE_SIZE)" "$(PI5_CMDLINE)" "$(ARM64_OBJCOPY)"

# This runs the generic QEMU virt model, not the Raspberry Pi 5 SD image.
# The kernel is loaded directly so QEMU supplies its own machine DTB.
run-arm64-qemu: kernel-arm64
	PRISM_ARM64_KERNEL="$(abspath $(ARM64_KERNEL))" sys/kern/run-arm64-qemu.sh

pi5: pi5-image

# Build the SD image, then test the kernel on QEMU virt with a Cortex-A76.
# QEMU does not emulate Raspberry Pi firmware/BCM2712 and does not boot the SD image.
pi5-qemu: pi5-image
	PRISM_ARM64_KERNEL="$(abspath $(ARM64_KERNEL))" PRISM_ARM64_CPU=cortex-a76 sys/kern/run-arm64-qemu.sh

