/* SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * hello.kmod: the smallest module, to start from.
 */
#include <prismos/module.h>

KM_MODULE("hello", "GPL-3.0-or-later", "says hello, does nothing else");

int km_init(void)
{
	km_printf("hello: loaded, up for %lu ms", (unsigned long)(km_now_us() / 1000));
	return 0;
}

void km_exit(void)
{
	km_printf("hello: goodbye");
}
