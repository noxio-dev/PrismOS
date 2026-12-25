/*-
 * SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * Minimal libintl for PrismOS (no catalogs, identity translation).
 */
#ifndef _LIBINTL_H
#define _LIBINTL_H 1

#ifdef __cplusplus
extern "C" {
#endif

/* GNU libintl.h only defines the no-op marker; `_` and N_ belong to the
 * project's own headers (GLib defines them in glibintl.h / gi18n.h). */
#define gettext_noop(String) String

char *gettext(const char *__msgid)
	__attribute__((__format_arg__(1)));
char *dgettext(const char *__domainname, const char *__msgid)
	__attribute__((__format_arg__(2)));
char *dcgettext(const char *__domainname, const char *__msgid,
                int __category)
	__attribute__((__format_arg__(2)));
char *ngettext(const char *__msgid1, const char *__msgid2,
               unsigned long int __n)
	__attribute__((__format_arg__(1)));
char *dngettext(const char *__domainname, const char *__msgid1,
                const char *__msgid2, unsigned long int __n)
	__attribute__((__format_arg__(2)));
char *dcngettext(const char *__domainname, const char *__msgid1,
                 const char *__msgid2, unsigned long int __n,
                 int __category)
	__attribute__((__format_arg__(2)));
char *textdomain(const char *__domainname);
char *bindtextdomain(const char *__domainname, const char *__dirname);
char *bind_textdomain_codeset(const char *__domainname,
                              const char *__codeset);

#ifdef __cplusplus
}
#endif

#endif
