#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# Replace the kernel and its modules in an installed PrismOS; the rest of the
# system, the user's files included, stays.  After `make build/kernel modules`
# (or `make dev`), as root:
#
#     tools/update.sh /dev/disk/by-id/usb-...-part3    the "PrismOS root" partition
#     tools/update.sh /mnt                             or where it is mounted
#
# Not enough when the loader or a program changed: that takes a new image.
set -eu

die() { echo "update.sh: $*" >&2; exit 1; }

[ $# = 1 ] || die "usage: $0 PARTITION|DIRECTORY"
build=$(cd "$(dirname "$0")/.." && pwd)/build
[ -f "$build/kernel" ] || die "no $build/kernel: run make first"

if [ -d "$1" ]; then
	root=$1
else
	[ -b "$1" ] || die "$1: no such partition"
	[ "$(lsblk -dno PARTLABEL "$1")" = "PrismOS root" ] || die "$1 is not a PrismOS root partition"
	part=$(readlink -f "$1")
	! grep -q "^$part " /proc/mounts || die "$1 is mounted: give its directory instead"
	root=$(mktemp -d)
	trap 'umount "$root" 2>/dev/null; rmdir "$root"' EXIT
	mount -t ext4 "$part" "$root"
fi

[ -f "$root/boot/kernel/kernel" ] || die "$1 holds no PrismOS"
set -- "$root"/usr/lib/modules/*/
[ $# = 1 ] && [ -d "$1" ] || die "expected one directory in usr/lib/modules"

# Beside the old one, then renamed: a cut leaves one or the other, whole.
put() {
	cp "$1" "$2.new"
	chmod "$3" "$2.new"
	sync "$2.new"
	mv "$2.new" "$2"
	cmp "$1" "$2"
	echo "updated ${2#"$root"}"
}
n=0
for m in "$build"/modules/*.kmod; do
	[ -f "$m" ] || die "no module in $build/modules: run make first"
	put "$m" "$1$(basename "$m")" 644
	n=$((n + 1))
done
put "$build/kernel" "$root/boot/kernel/kernel" 755
sync
echo "kernel and $n modules replaced"
