#!/bin/sh
#-
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# The --build of a port's configure: what its config.guess says, which knows
# every system but PrismOS.  There (native.sh) build and host are the same and
# configure may run what it compiles.
#
#   --build="$(sh usr/ports/toolchain/guess.sh "$SRCDIR/config.guess")"
#
# A second argument names the --host of a port that calls itself something else.
case $(uname -s) in
PrismOS) echo "${2:-x86_64-prismos}" ;;
*)       exec sh "$1" ;;
esac
