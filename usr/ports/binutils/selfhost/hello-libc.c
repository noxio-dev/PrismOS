/* SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * Phase 5.1's second program: this file is compiled on the host (there is
 * no compiler on the target until phase 5.2) into hello-libc.o by the
 * cross gcc with prism-cc's compile flags; on PrismOS the native `ld` links
 * that object against /usr/lib/libc.a with the crt sandwich, and the kernel
 * runs the result:
 *
 *   ld -pie --no-dynamic-linker -z separate-code -z max-page-size=4096 \
 *      -z noexecstack -z norelro -e _start -o hello-libc \
 *      /usr/lib/Scrt1.o /usr/lib/crti.o <crtbeginS.o> hello-libc.o \
 *      --start-group /usr/lib/libc.a <libgcc.a> --end-group \
 *      <crtendS.o> /usr/lib/crtn.o
 *
 * It touches what a real link has to get right: stdio and a format
 * (printf), a pointer in .data.rel.ro-ish storage (the table, which needs
 * R_X86_64_RELATIVE relocations the native ld must emit and the kernel's
 * loader apply), argv (the System V stack), and an exit status.
 */
#include <stdio.h>

static const char *const words[] = { "native", "ld", "linked", "libc.a" };

int main(int argc, char **argv)
{
	(void)argv;
	printf("%s %s %s %s (argc=%d)\n", words[0], words[1], words[2], words[3], argc);
	return 0;
}
