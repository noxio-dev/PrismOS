/*-
 * SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * Minimal iconv for mlibc / PrismOS.
 *
 * mlibc has no iconv at all.  GLib's configure/meson looks `iconv.pc` up and
 * its gconvert.c calls iconv_open() for conversions the internal UTF-8 path
 * does not cover; GTK and friends expect the header to exist.  This shim
 * implements the handful of encodings the ports actually use: UTF-8, ASCII,
 * ISO-8859-1 (LATIN1), and UTF-16BE, UCS-2BE and WCHAR_T for xorriso.  Anything else makes iconv_open() fail with
 * EINVAL, so GLib's own UTF-8 fallback takes over.
 */
#ifndef _PRISM_ICONV_H
#define _PRISM_ICONV_H
#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef void *iconv_t;

iconv_t iconv_open(const char *tocode, const char *fromcode);
size_t iconv(iconv_t cd, char **restrict inbuf, size_t *restrict inbytesleft,
             char **restrict outbuf, size_t *restrict outbytesleft);
int iconv_close(iconv_t cd);

#ifdef __cplusplus
}
#endif
#endif
