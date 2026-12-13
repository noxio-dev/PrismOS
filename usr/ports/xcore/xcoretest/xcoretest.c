/*-
 * SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * xcoretest -- the check program of ports/xcore.  Linked against
 * libX11.a + libxcb.a + libXau.a + libc.a: the link is the closure check, and
 * it runs results known in advance WITHOUT an X server:
 *
 *   libXau    XauFileName() answers
 *   libxcb    xcb_connect() to a display nobody serves fails cleanly
 *             (AF_UNIX connect path, error reporting, disconnect)
 *   libX11    XOpenDisplay() on that display returns NULL; XDisplayName()
 *             echoes a display name; the keysym tables (the output of the
 *             native makekeys) map "Return" to 0xff0d and 0x61 to "a"
 *
 * Prints `xcoretest: N/N checks passed` and exits 0 when all pass.
 */
#include <stdio.h>
#include <string.h>
#include <stdlib.h>

#include <X11/Xlib.h>
#include <X11/Xauth.h>
#include <xcb/xcb.h>

static int checks, passed;

static void check(const char *what, int ok)
{
	checks++;
	if (ok)
		passed++;
	printf("  [%s] %s\n", ok ? " ok " : "FAIL", what);
}

int main(void)
{
	/* a display number nothing listens on */
	const char *dpy = ":97";
	const char *name;
	char *ks;

	/* ---- libXau ---- */
	{
		char *f = XauFileName();

		check("XauFileName() answers", f != NULL && f[0] != '\0');
	}

	/* ---- libxcb ---- */
	{
		xcb_connection_t *c = xcb_connect(dpy, NULL);

		check("xcb_connect() returns a connection object", c != NULL);
		if (c != NULL) {
			check("xcb_connection_has_error() reports the missing server",
			      xcb_connection_has_error(c) != 0);
			xcb_disconnect(c);
		}
	}

	/* ---- libX11 ---- */
	check("XOpenDisplay() on a missing server returns NULL",
	      XOpenDisplay(dpy) == NULL);

	name = XDisplayName(dpy);
	check("XDisplayName() echoes the display name",
	      name != NULL && strcmp(name, dpy) == 0);

	check("XStringToKeysym(\"Return\") == 0xff0d",
	      XStringToKeysym("Return") == 0xff0dUL);

	ks = XKeysymToString(0x61);
	check("XKeysymToString(0x61) == \"a\"", ks != NULL && strcmp(ks, "a") == 0);

	printf("xcoretest: %d/%d checks passed\n", passed, checks);
	return passed == checks ? 0 : 1;
}
