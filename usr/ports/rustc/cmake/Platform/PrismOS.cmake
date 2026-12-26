# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (c) 2026 noxio-dev
#
# What cmake has to know about CMAKE_SYSTEM_NAME=PrismOS.
set(UNIX 1)
set(CMAKE_DL_LIBS "")
include(Platform/UnixPaths)
