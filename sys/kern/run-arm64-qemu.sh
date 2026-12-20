#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
qemu_bin="${PRISM_QEMU:-qemu-system-aarch64}"
kernel="${PRISM_ARM64_KERNEL:-$repo_root/sys/kern/target/aarch64-unknown-none-softfloat/release/kernel}"
memory="${PRISM_ARM64_MEMORY:-256M}"
cpus="${PRISM_ARM64_CPUS:-4}"
cpu="${PRISM_ARM64_CPU:-cortex-a76}"
if [[ -n "${PRISM_QEMU_DISPLAY:-}" ]]; then
    display="$PRISM_QEMU_DISPLAY"
elif [[ -n "${WAYLAND_DISPLAY:-}" ]]; then
    display=sdl
elif [[ -n "${DISPLAY:-}" ]]; then
    display=gtk
else
    display=none
fi
serial="${PRISM_QEMU_SERIAL:-stdio}"
cmdline="${PRISM_ARM64_CMDLINE:-splash}"

if [[ ! -f "$kernel" ]]; then
    printf 'ARM64 kernel not found: %s\nBuild with: cargo build --release --target aarch64-unknown-none-softfloat\n' "$kernel" >&2
    exit 1
fi

dtb="$(mktemp /tmp/prismos-arm64-XXXXXX.dtb)"
trap 'rm -f "$dtb"' EXIT

# QEMU's direct ELF boot enters with x0=0. Ask the same machine model to
# generate its FDT, then pass that blob through fw_cfg to the kernel.
"$qemu_bin" \
    -M "virt,gic-version=3,dumpdtb=$dtb" \
    -cpu "$cpu" -m "$memory" -smp "$cpus" \
    -display none -serial none -monitor none \
    -device ramfb -device qemu-xhci -device usb-kbd

qemu_args=(
    -M virt,gic-version=3
    -cpu "$cpu" -m "$memory" -smp "$cpus"
    -display "$display" -serial "$serial" -monitor none -no-reboot
    -device ramfb -device qemu-xhci -device usb-kbd
    -fw_cfg "name=opt/prismos/dtb,file=$dtb"
    -fw_cfg "name=opt/prismos/cmdline,string=$cmdline"
    -kernel "$kernel"
)
"$qemu_bin" "${qemu_args[@]}"
