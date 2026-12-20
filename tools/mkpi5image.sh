#!/usr/bin/env bash
set -euo pipefail

boot_files="$1"
kernel_elf="$2"
image="$3"
image_size="$4"
cmdline="$5"
objcopy="$6"

command -v parted >/dev/null || { echo 'parted is required' >&2; exit 1; }
command -v mkfs.vfat >/dev/null || { echo 'mkfs.vfat is required' >&2; exit 1; }
command -v mcopy >/dev/null || { echo 'mcopy (mtools) is required' >&2; exit 1; }
command -v "$objcopy" >/dev/null || { echo "objcopy not found: $objcopy" >&2; exit 1; }

stage="${image}.stage"
rm -rf "$stage"
mkdir -p "$stage"
trap 'rm -rf "$stage"' EXIT

for file in start4.elf fixup4.dat bcm2712-rpi-5-b.dtb bcm2711-rpi-4-b.dtb; do
	if [[ ! -f "$boot_files/$file" ]]; then
		echo "Required Raspberry Pi boot file missing: $boot_files/$file" >&2
		exit 1
	fi
	cp "$boot_files/$file" "$stage/$file"
done
cat > "$stage/config.txt" <<'CONFIG'
arm_64bit=1
enable_uart=1
kernel_address=0x40080000
device_tree_address=0x10000
[pi4]
kernel=kernel8.img
[pi5]
kernel=kernel_2712.img
CONFIG
printf '%s\n' "$cmdline" > "$stage/cmdline.txt"
"$objcopy" -O binary "$kernel_elf" "$stage/kernel_2712.img"
cp "$stage/kernel_2712.img" "$stage/kernel8.img"

rm -f "$image"
truncate -s "$image_size" "$image"
# Raspberry Pi boot firmware scans FAT partitions on the card. Make a normal
# MBR disk with one FAT32 partition beginning at 1 MiB (sector 2048).
parted -s "$image" mklabel msdos mkpart primary fat32 1MiB 100% set 1 lba on
mkfs.vfat -F 32 -n PRISMOS --offset 2048 "$image" >/dev/null
mcopy -s -i "${image}@@1048576" "$stage"/* ::/
rm -rf "$stage"
trap - EXIT
printf 'Pi 5 SD image ready: %s\n' "$image"
printf 'Firmware boot files: %s\n' "$boot_files"
printf 'Kernel payload: kernel_2712.img (raw AArch64 image)\n'
