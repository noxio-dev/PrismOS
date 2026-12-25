/*-
 * SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * Minimal libintl for PrismOS: no translation catalogs, the identity
 * conversion (returns the msgid as-is), which is what a system without
 * /usr/share/locale needs.  GLib links it and calls these unconditionally.
 */
#include <libintl.h>
#include <stddef.h>

static const char *current_domain = "messages";
static const char *current_dir = "/usr/share/locale";

char *gettext(const char *msgid)
{
	return (char *)(msgid ? msgid : "");
}

char *dgettext(const char *domainname, const char *msgid)
{
	(void)domainname;
	return gettext(msgid);
}

char *dcgettext(const char *domainname, const char *msgid, int category)
{
	(void)domainname;
	(void)category;
	return gettext(msgid);
}

char *ngettext(const char *msgid1, const char *msgid2, unsigned long int n)
{
	return (char *)(n == 1 ? (msgid1 ? msgid1 : "") : (msgid2 ? msgid2 : ""));
}

char *dngettext(const char *domainname, const char *msgid1,
                const char *msgid2, unsigned long int n)
{
	(void)domainname;
	return ngettext(msgid1, msgid2, n);
}

char *dcngettext(const char *domainname, const char *msgid1,
                 const char *msgid2, unsigned long int n, int category)
{
	(void)domainname;
	(void)category;
	return ngettext(msgid1, msgid2, n);
}

char *textdomain(const char *domainname)
{
	if (domainname && *domainname)
		current_domain = domainname;
	return (char *)current_domain;
}

char *bindtextdomain(const char *domainname, const char *dirname)
{
	(void)domainname;
	if (dirname)
		current_dir = dirname;
	return (char *)current_dir;
}

char *bind_textdomain_codeset(const char *domainname, const char *codeset)
{
	(void)domainname;
	return (char *)(codeset ? codeset : "UTF-8");
}
