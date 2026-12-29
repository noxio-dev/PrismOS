#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# On PrismOS: build/toolchain/usr, where the ports and tools/prism.py look for
# the cross toolchain, made of links to the dev image's own compiler and C
# library.  The same recipes then build PrismOS programs natively:
#
#   sh usr/ports/toolchain/native.sh
#   sh usr/ports/bash/build.sh
set -e

[ "$(uname -s)" = PrismOS ] || { echo "native.sh: this is not PrismOS" >&2; exit 1; }
T=$(cd "$(dirname "$0")/../../.." && pwd)/build/toolchain/usr
for t in gcc ar ld nm objdump ranlib readelf strip; do
        [ -x "/usr/bin/x86_64-prismos-$t" ] || { echo "native.sh: no x86_64-prismos-$t (not the dev image?)" >&2; exit 1; }
done
mkdir -p "$T/x86_64-prismos"
ln -sfn /usr/bin "$T/bin"
ln -sfn /usr "$T/x86_64-prismos/usr"
ln -sfn /usr/lib "$T/x86_64-prismos/lib"	# where Mesa looks for libstdc++.so.6
echo "native.sh: $T uses this system's gcc and mlibc"
