/* SPDX-License-Identifier: GPL-3.0-or-later */
/* Copyright (c) 2026 noxio-dev */
/* The C library has no iconv: the three files of the JDK that ask for it get the
 * one of usr/ports/glib, whole.  Before the system's: glib's package leaves its
 * header there, without a library. */
#ifndef PRISM_JDK_ICONV_H
#define PRISM_JDK_ICONV_H
#include "../../../glib/compat/include/iconv.h"
#include "../../../glib/compat/iconv.c"
#endif
