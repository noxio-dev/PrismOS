/* SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * unit.c -- unit files: lookup, parsing, dependency linking, enablement.
 *
 * A unit is a .service or a .target.  Its file is an INI document
 * ([Unit] / [Service] / [Install]) found in the search path (highest
 * priority first, /etc/serviced/system before /usr/lib/serviced/system).  The
 * loader understands what systemd's does for the subset serviced implements:
 *
 *   - template units (getty@.service) instantiated by name (getty@tty0),
 *     with the %n %p %i %I %f %t %H %% specifiers;
 *   - drop-ins (foo.service.d/NAME.conf), merged in filename order;
 *   - dependency directories (foo.target.wants/, foo.target.requires/),
 *     which is where `service enable` puts its symlinks;
 *   - masking (a symlink to /dev/null) and aliases (a symlink to another
 *     unit's file);
 *   - implicit dependencies: a service orders itself after basic.target,
 *     a target orders itself after every unit it pulls in.
 */
#include "serviced.h"

#include <ctype.h>
#include <dirent.h>
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define UNIT_FILE_MAX (64 * 1024)

static const dep_t reverse_of[D_FORWARD_MAX] = {
        [D_REQUIRES] = D_REQUIRED_BY,
        [D_WANTS] = D_WANTED_BY,
        [D_REQUISITE] = D_REQUISITE_OF,
        [D_BINDS_TO] = D_BOUND_BY,
        [D_PART_OF] = D_CONSISTS_OF,
        [D_CONFLICTS] = D_CONFLICTED_BY,
        [D_BEFORE] = D_AFTER,
        [D_AFTER] = D_BEFORE,
        [D_ON_FAILURE] = D_ON_FAILURE_OF,
};

static const char *const dep_names_tab[D_MAX] = {
        [D_REQUIRES] = "Requires", [D_WANTS] = "Wants", [D_REQUISITE] = "Requisite",
        [D_BINDS_TO] = "BindsTo", [D_PART_OF] = "PartOf", [D_CONFLICTS] = "Conflicts",
        [D_BEFORE] = "Before", [D_AFTER] = "After", [D_ON_FAILURE] = "OnFailure",
        [D_REQUIRED_BY] = "RequiredBy", [D_WANTED_BY] = "WantedBy",
        [D_REQUISITE_OF] = "RequisiteOf", [D_BOUND_BY] = "BoundBy",
        [D_CONSISTS_OF] = "ConsistsOf", [D_CONFLICTED_BY] = "ConflictedBy",
        [D_ON_FAILURE_OF] = "OnFailureOf",
};

const char *dep_name(dep_t d)
{
        return d < D_MAX ? dep_names_tab[d] : "?";
}

const char *unit_type_name(unit_type_t t)
{
        return t == UNIT_SERVICE ? "service" : "target";
}

const char *load_state_name(load_state_t s)
{
        switch (s) {
        case LOAD_STUB: return "stub";
        case LOAD_LOADED: return "loaded";
        case LOAD_NOT_FOUND: return "not-found";
        case LOAD_ERROR: return "error";
        case LOAD_MASKED: return "masked";
        }
        return "?";
}

const char *active_state_name(active_state_t s)
{
        switch (s) {
        case ACTIVE_INACTIVE: return "inactive";
        case ACTIVE_ACTIVATING: return "activating";
        case ACTIVE_ACTIVE: return "active";
        case ACTIVE_RELOADING: return "reloading";
        case ACTIVE_DEACTIVATING: return "deactivating";
        case ACTIVE_FAILED: return "failed";
        }
        return "?";
}

/* ----------------------------------------------------------- warnings */

static void unit_warn(manager_t *m, unit_t *u, const char *path, int line, const char *fmt, ...) __attribute__((format(printf, 5, 6)));

static void unit_warn(manager_t *m, unit_t *u, const char *path, int line, const char *fmt, ...)
{
        va_list ap;
        va_start(ap, fmt);
        char *msg = xvasprintf(fmt, ap);
        va_end(ap);
        u->n_warnings++;
        if (line > 0)
                log_msg(PD_WARN, "%s:%d: %s", path ? path : u->name, line, msg);
        else
                log_msg(PD_WARN, "%s: %s", path ? path : u->name, msg);
        free(msg);
        (void)m;
}

/* ------------------------------------------------------------ ulist */

static void ulist_add(ulist_t *l, unit_t *u)
{
        for (size_t i = 0; i < l->n; i++)
                if (l->v[i] == u)
                        return;
        if (l->n == l->cap) {
                l->cap = l->cap ? l->cap * 2 : 4;
                l->v = xrealloc(l->v, l->cap * sizeof(unit_t *));
        }
        l->v[l->n++] = u;
}

static void ulist_clear(ulist_t *l)
{
        free(l->v);
        l->v = NULL;
        l->n = l->cap = 0;
}

void unit_add_dep(unit_t *a, dep_t d, unit_t *b)
{
        if (a == b)
                return;
        ulist_add(&a->deps[d], b);
        ulist_add(&b->deps[reverse_of[d]], a);
}

/* ------------------------------------------------------------- lookup */

static bool unit_has_name(const unit_t *u, const char *name)
{
        if (strcmp(u->name, name) == 0)
                return true;
        return strv_contains(&u->aliases, name);
}

unit_t *unit_find(manager_t *m, const char *name)
{
        for (size_t i = 0; i < m->n_units; i++)
                if (unit_has_name(m->units[i], name))
                        return m->units[i];
        return NULL;
}

static int unit_type_from_name(const char *name, unit_type_t *t)
{
        if (str_suffix(name, ".service")) {
                *t = UNIT_SERVICE;
                return 0;
        }
        if (str_suffix(name, ".target")) {
                *t = UNIT_TARGET;
                return 0;
        }
        return -EINVAL;
}

static unit_t *unit_new(manager_t *m, const char *name, unit_type_t t)
{
        unit_t *u = xcalloc(1, sizeof(*u));
        u->name = xstrdup(name);
        u->type = t;
        u->load = LOAD_STUB;
        u->default_deps = true;
        u->sl_burst = m->def_sl_burst;
        u->sl_interval_ms = m->def_sl_interval;
        if (t == UNIT_SERVICE)
                svc_new(u);
        const char *at = strchr(name, '@');
        if (at) {
                const char *dot = strrchr(name, '.');
                if (dot && dot > at) {
                        if (dot == at + 1)
                                u->is_template = true;
                        else
                                u->instance = xstrndup(at + 1, (size_t)(dot - at - 1));
                }
        }
        if (m->n_units == m->cap_units) {
                m->cap_units = m->cap_units ? m->cap_units * 2 : 32;
                m->units = xrealloc(m->units, m->cap_units * sizeof(unit_t *));
        }
        m->units[m->n_units++] = u;
        return u;
}

/* --------------------------------------------------------- specifiers */

static char *name_prefix(const unit_t *u)
{
        const char *at = strchr(u->name, '@');
        if (at)
                return xstrndup(u->name, (size_t)(at - u->name));
        const char *dot = strrchr(u->name, '.');
        return xstrndup(u->name, dot ? (size_t)(dot - u->name) : strlen(u->name));
}

char *unit_expand_specifiers(const unit_t *u, const char *s, bool *ok)
{
        sb_t b;
        sb_init(&b);
        *ok = true;
        for (; *s; s++) {
                if (*s != '%') {
                        sb_putc(&b, *s);
                        continue;
                }
                s++;
                char *tmp = NULL;
                switch (*s) {
                case '%': sb_putc(&b, '%'); break;
                case 'n':
                case 'N': sb_puts(&b, u->name); break;
                case 'p': tmp = name_prefix(u); sb_puts(&b, tmp); break;
                case 'P': {
                        char *p = name_prefix(u);
                        tmp = unescape_name(p);
                        free(p);
                        sb_puts(&b, tmp);
                        break;
                }
                case 'i': sb_puts(&b, u->instance ? u->instance : ""); break;
                case 'I':
                        tmp = unescape_name(u->instance ? u->instance : "");
                        sb_puts(&b, tmp);
                        break;
                case 'f': {
                        char *base = u->instance ? xstrdup(u->instance) : name_prefix(u);
                        tmp = unescape_name(base);
                        free(base);
                        if (tmp[0] != '/')
                                sb_putc(&b, '/');
                        sb_puts(&b, tmp);
                        break;
                }
                case 't': sb_puts(&b, "/run"); break;
                case 'H': {
                        char h[256] = "localhost";
                        gethostname(h, sizeof(h) - 1);
                        h[sizeof(h) - 1] = 0;
                        sb_puts(&b, h);
                        break;
                }
                default:
                        *ok = false;
                        sb_putc(&b, '%');
                        if (*s)
                                sb_putc(&b, *s);
                        else
                                s--;
                        break;
                }
                free(tmp);
        }
        return sb_take(&b);
}

/* ------------------------------------------------------- the parser */

typedef enum { SEC_NONE, SEC_UNIT, SEC_SERVICE, SEC_INSTALL, SEC_OTHER } section_t;

static void add_names(manager_t *m, unit_t *u, strv_t *dst, const char *val, const char *path, int line)
{
        strv_t w = {0};
        if (split_words(val, &w) < 0) {
                unit_warn(m, u, path, line, "unbalanced quoting in '%s'", val);
                strv_clear(&w);
                return;
        }
        for (size_t i = 0; i < w.n; i++) {
                bool ok;
                char *e = unit_expand_specifiers(u, w.v[i], &ok);
                if (!ok)
                        unit_warn(m, u, path, line, "unknown specifier in '%s'", w.v[i]);
                if (!unit_name_valid(e)) {
                        unit_warn(m, u, path, line, "invalid unit name '%s'", e);
                        free(e);
                        continue;
                }
                if (!strv_contains(dst, e))
                        strv_push(dst, e);
                else
                        free(e);
        }
        strv_clear(&w);
}

static void add_condition(manager_t *m, unit_t *u, cond_kind_t kind, bool assertion, const char *val)
{
        (void)m;
        bool neg = false;
        if (*val == '!') {
                neg = true;
                val++;
        }
        u->conds = xrealloc(u->conds, (u->n_conds + 1) * sizeof(cond_t));
        cond_t *c = &u->conds[u->n_conds++];
        c->kind = kind;
        c->negate = neg;
        c->assertion = assertion;
        c->arg = xstrdup(val);
}

static const struct {
        const char *key;
        cond_kind_t kind;
} cond_keys[] = {
        {"PathExists", COND_PATH_EXISTS}, {"PathIsDirectory", COND_PATH_IS_DIR},
        {"FileNotEmpty", COND_FILE_NOT_EMPTY}, {"FileIsExecutable", COND_FILE_EXEC},
        {"KernelCommandLine", COND_CMDLINE}, {NULL, 0},
};

static int handle_unit_key(manager_t *m, unit_t *u, const char *key, const char *val, const char *path, int line)
{
        static const struct {
                const char *key;
                dep_t dep;
        } deps[] = {
                {"Requires", D_REQUIRES}, {"Wants", D_WANTS}, {"Requisite", D_REQUISITE},
                {"BindsTo", D_BINDS_TO}, {"PartOf", D_PART_OF}, {"Conflicts", D_CONFLICTS},
                {"Before", D_BEFORE}, {"After", D_AFTER}, {"OnFailure", D_ON_FAILURE},
                {NULL, 0},
        };
        bool b;
        uint64_t v;

        for (int i = 0; deps[i].key; i++) {
                if (strcmp(key, deps[i].key) == 0) {
                        if (!*val)
                                strv_clear(&u->dep_names[deps[i].dep]);
                        else
                                add_names(m, u, &u->dep_names[deps[i].dep], val, path, line);
                        return 0;
                }
        }
        if (!strcmp(key, "Description")) {
                bool ok;
                free(u->description);
                u->description = unit_expand_specifiers(u, val, &ok);
                return 0;
        }
        if (!strcmp(key, "Documentation") || !strcmp(key, "SourcePath") || !strcmp(key, "Documentation="))
                return 0;
        if (!strcmp(key, "DefaultDependencies")) {
                if (parse_bool(val, &b) < 0)
                        goto bad;
                u->default_deps = b;
                return 0;
        }
        if (!strcmp(key, "AllowIsolate")) {
                if (parse_bool(val, &b) < 0)
                        goto bad;
                u->allow_isolate = b;
                return 0;
        }
        if (!strcmp(key, "IgnoreOnIsolate")) {
                if (parse_bool(val, &b) < 0)
                        goto bad;
                u->ignore_on_isolate = b;
                return 0;
        }
        if (!strcmp(key, "RefuseManualStart")) {
                if (parse_bool(val, &b) < 0)
                        goto bad;
                u->refuse_manual_start = b;
                return 0;
        }
        if (!strcmp(key, "RefuseManualStop")) {
                if (parse_bool(val, &b) < 0)
                        goto bad;
                u->refuse_manual_stop = b;
                return 0;
        }
        if (!strcmp(key, "StartLimitIntervalSec")) {
                if (parse_span_ms(val, &v) < 0)
                        goto bad;
                u->sl_interval_ms = v;
                u->sl_set = true;
                return 0;
        }
        if (!strcmp(key, "StartLimitBurst")) {
                if (parse_u64(val, &v) < 0 || v > 1000)
                        goto bad;
                u->sl_burst = (unsigned)v;
                return 0;
        }
        for (int pass = 0; pass < 2; pass++) {
                const char *pre = pass ? "Assert" : "Condition";
                size_t pl = strlen(pre);
                if (!strncmp(key, pre, pl)) {
                        for (int i = 0; cond_keys[i].key; i++)
                                if (!strcmp(key + pl, cond_keys[i].key)) {
                                        if (!*val) {
                                                /* an empty assignment drops the earlier ones */
                                                for (size_t k = 0; k < u->n_conds; k++)
                                                        free(u->conds[k].arg);
                                                free(u->conds);
                                                u->conds = NULL;
                                                u->n_conds = 0;
                                        } else {
                                                bool ok;
                                                char *e = unit_expand_specifiers(u, val, &ok);
                                                add_condition(m, u, cond_keys[i].kind, pass == 1, e);
                                                free(e);
                                        }
                                        return 0;
                                }
                }
        }
        return 1;
bad:
        unit_warn(m, u, path, line, "invalid value '%s' for %s=", val, key);
        return 0;
}

static int handle_install_key(manager_t *m, unit_t *u, const char *key, const char *val, const char *path, int line)
{
        if (!strcmp(key, "WantedBy"))
                add_names(m, u, &u->wanted_by, val, path, line);
        else if (!strcmp(key, "RequiredBy"))
                add_names(m, u, &u->required_by, val, path, line);
        else if (!strcmp(key, "Also"))
                add_names(m, u, &u->also, val, path, line);
        else if (!strcmp(key, "Alias"))
                add_names(m, u, &u->install_alias, val, path, line);
        else if (!strcmp(key, "DefaultInstance")) {
                free(u->default_instance);
                u->default_instance = xstrdup(val);
        } else
                return 1;
        return 0;
}

/* One logical line at a time: continuation lines are joined by the caller. */
static void parse_line(manager_t *m, unit_t *u, section_t *sec, char *line, const char *path, int lineno)
{
        char *s = str_strip(line);
        if (!*s || *s == '#' || *s == ';')
                return;
        if (*s == '[') {
                char *e = strchr(s, ']');
                if (!e || e[1]) {
                        unit_warn(m, u, path, lineno, "malformed section header");
                        *sec = SEC_OTHER;
                        return;
                }
                *e = 0;
                s++;
                if (!strcmp(s, "Unit"))
                        *sec = SEC_UNIT;
                else if (!strcmp(s, "Install"))
                        *sec = SEC_INSTALL;
                else if (!strcmp(s, "Service")) {
                        if (u->type != UNIT_SERVICE) {
                                unit_warn(m, u, path, lineno, "[Service] section in a unit that is not a service, ignored");
                                *sec = SEC_OTHER;
                        } else
                                *sec = SEC_SERVICE;
                } else {
                        unit_warn(m, u, path, lineno, "unknown section [%s], ignored", s);
                        *sec = SEC_OTHER;
                }
                return;
        }
        char *eq = strchr(s, '=');
        if (!eq) {
                unit_warn(m, u, path, lineno, "missing '=' in '%s'", s);
                return;
        }
        *eq = 0;
        char *key = str_strip(s);
        char *val = str_strip(eq + 1);
        if (*sec == SEC_NONE) {
                unit_warn(m, u, path, lineno, "assignment outside of a section");
                return;
        }
        if (*sec == SEC_OTHER)
                return;

        int r = 1;
        if (*sec == SEC_UNIT)
                r = handle_unit_key(m, u, key, val, path, lineno);
        else if (*sec == SEC_INSTALL)
                r = handle_install_key(m, u, key, val, path, lineno);
        else if (*sec == SEC_SERVICE) {
                char *err = NULL;
                bool ok;
                char *e = unit_expand_specifiers(u, val, &ok);
                if (!ok)
                        unit_warn(m, u, path, lineno, "unknown specifier in %s=", key);
                r = svc_parse_key(m, u, key, e, &err);
                if (r > 0 && !strncmp(key, "StartLimit", 10)) {
                        /* systemd moved these to [Unit]; older unit files still have them here */
                        unit_warn(m, u, path, lineno, "%s= belongs in the [Unit] section", key);
                        r = handle_unit_key(m, u, key, e, path, lineno);
                }
                free(e);
                if (r < 0) {
                        unit_warn(m, u, path, lineno, "%s=: %s", key, err ? err : "invalid value");
                        r = 0;
                }
                free(err);
        }
        if (r > 0)
                unit_warn(m, u, path, lineno, "unknown key %s=", key);
}

static int parse_text(manager_t *m, unit_t *u, char *text, const char *path)
{
        section_t sec = SEC_NONE;
        int lineno = 0;
        sb_t cont;
        sb_init(&cont);
        int start_line = 0;
        char *p = text;
        while (p && *p) {
                char *nl = strchr(p, '\n');
                if (nl)
                        *nl = 0;
                lineno++;
                size_t l = strlen(p);
                if (l && p[l - 1] == '\r')
                        p[--l] = 0;
                if (l && p[l - 1] == '\\') {
                        if (!cont.len)
                                start_line = lineno;
                        sb_putn(&cont, p, l - 1);
                        sb_putc(&cont, ' ');
                } else if (cont.len) {
                        sb_puts(&cont, p);
                        parse_line(m, u, &sec, cont.s, path, start_line);
                        sb_free(&cont);
                } else {
                        parse_line(m, u, &sec, p, path, lineno);
                }
                p = nl ? nl + 1 : NULL;
        }
        if (cont.len) {
                parse_line(m, u, &sec, cont.s, path, start_line);
                sb_free(&cont);
        }
        return 0;
}

static int parse_file(manager_t *m, unit_t *u, const char *path)
{
        size_t len;
        char *text = read_file(path, UNIT_FILE_MAX, &len);
        if (!text)
                return -errno;
        if (len >= UNIT_FILE_MAX) {
                free(text);
                return -EFBIG;
        }
        parse_text(m, u, text, path);
        free(text);
        return 0;
}

/* ------------------------------------------------------------ loading */

static int sort_cmp(const void *a, const void *b)
{
        return strcmp(*(char *const *)a, *(char *const *)b);
}

/* Entries of a directory, sorted, "." and ".." left out. */
static int list_dir(const char *path, strv_t *out)
{
        DIR *d = opendir(path);
        if (!d)
                return -errno;
        struct dirent *e;
        while ((e = readdir(d))) {
                if (e->d_name[0] == '.')
                        continue;
                strv_pushd(out, e->d_name);
        }
        closedir(d);
        if (out->n > 1)
                qsort(out->v, out->n, sizeof(char *), sort_cmp);
        return 0;
}

typedef enum { FRAG_NONE, FRAG_FILE, FRAG_MASKED, FRAG_ALIAS } frag_kind_t;

/* Where is `name`'s file?  A symlink to /dev/null masks it, a symlink to a
 * differently named unit file makes it an alias (the target's name is
 * returned in *alias), except when it points at the template of the
 * instance it is named after. */
/* A unit file that is not INI at all but just the name of another unit on
 * its first line ("multi-user.target") is a pointer file: older images and
 * hand-made rootfs shipped default.target that way.  Read the first line
 * and say whether it is only a unit name. */
static frag_kind_t pointer_file_alias(const char *path, const char *name, char **alias)
{
        FILE *f = fopen(path, "r");
        if (!f)
                return FRAG_FILE;
        char line[512];
        frag_kind_t k = FRAG_FILE;
        while (fgets(line, sizeof(line), f)) {
                char *s = str_strip(line);
                if (!*s || *s == '#' || *s == ';')
                        continue;
                /* The first real line decides: INI goes to the parser. */
                if (*s == '[' || strchr(s, '=') || strchr(s, ':'))
                        break;
                if (unit_name_valid(s) && unit_type_from_name(s, &(unit_type_t){0}) == 0 &&
                    strcmp(s, name) != 0) {
                        *alias = xstrdup(s);
                        k = FRAG_ALIAS;
                }
                break;
        }
        fclose(f);
        return k;
}

static frag_kind_t find_fragment(manager_t *m, const char *name, char **path, char **alias)
{
        *path = NULL;
        *alias = NULL;
        for (size_t i = 0; i < m->unit_dirs.n; i++) {
                char *p = xasprintf("%s/%s", m->unit_dirs.v[i], name);
                struct stat st;
                if (lstat(p, &st) < 0) {
                        free(p);
                        continue;
                }
                if (S_ISLNK(st.st_mode)) {
                        char buf[512];
                        ssize_t n = readlink(p, buf, sizeof(buf) - 1);
                        if (n > 0) {
                                buf[n] = 0;
                                if (!strcmp(buf, "/dev/null")) {
                                        *path = p;
                                        return FRAG_MASKED;
                                }
                                const char *tb = path_base(buf);
                                if (strcmp(tb, name) != 0 && unit_name_valid(tb)) {
                                        unit_type_t t;
                                        const char *at = strchr(name, '@');
                                        bool tmpl_of_us = at && strchr(tb, '@') &&
                                                strncmp(tb, name, (size_t)(at - name + 1)) == 0 &&
                                                tb[at - name + 1] == '.';
                                        if (!tmpl_of_us && unit_type_from_name(tb, &t) == 0) {
                                                *alias = xstrdup(tb);
                                                *path = p;
                                                return FRAG_ALIAS;
                                        }
                                }
                        }
                        if (stat(p, &st) < 0) {   /* a dangling link */
                                free(p);
                                continue;
                        }
                }
                if (!S_ISREG(st.st_mode)) {
                        free(p);
                        continue;
                }
                /* A plain-text pointer file ("multi-user.target" on one line)
                 * behaves like a symlink: it names the real unit. */
                frag_kind_t pk = pointer_file_alias(p, name, alias);
                if (pk == FRAG_ALIAS) {
                        *path = p;
                        return FRAG_ALIAS;
                }
                *path = p;
                return FRAG_FILE;
        }
        return FRAG_NONE;
}

static char *template_name_of(const char *name)
{
        const char *at = strchr(name, '@');
        const char *dot = strrchr(name, '.');
        if (!at || !dot || dot <= at + 1)
                return NULL;
        return xasprintf("%.*s%s", (int)(at - name + 1), name, dot);
}

/* The drop-ins for `name` over every directory: <dir>/<name>.d/NAME.conf,
 * highest-priority directory wins a filename, applied in filename order. */
static void collect_dropins(manager_t *m, const char *name, strv_t *paths)
{
        strv_t names = {0}, srcs = {0};
        for (size_t i = 0; i < m->unit_dirs.n; i++) {
                char *d = xasprintf("%s/%s.d", m->unit_dirs.v[i], name);
                strv_t ents = {0};
                if (list_dir(d, &ents) == 0) {
                        for (size_t k = 0; k < ents.n; k++) {
                                if (!str_suffix(ents.v[k], ".conf") || strv_contains(&names, ents.v[k]))
                                        continue;
                                strv_pushd(&names, ents.v[k]);
                                strv_push(&srcs, xasprintf("%s/%s", d, ents.v[k]));
                        }
                }
                strv_clear(&ents);
                free(d);
        }
        /* order by file name: sort pairs through "name\1path" keys */
        strv_t keys = {0};
        for (size_t i = 0; i < names.n; i++)
                strv_push(&keys, xasprintf("%s%c%s", names.v[i], '\1', srcs.v[i]));
        strv_sort(&keys);
        for (size_t i = 0; i < keys.n; i++)
                strv_pushd(paths, strchr(keys.v[i], '\1') + 1);
        strv_clear(&keys);
        strv_clear(&names);
        strv_clear(&srcs);
}

static void scan_dep_dirs(manager_t *m, unit_t *u)
{
        static const struct {
                const char *suffix;
                dep_t dep;
        } kinds[] = {{".wants", D_WANTS}, {".requires", D_REQUIRES}};
        char *tmpl = template_name_of(u->name);
        const char *names[2] = {u->name, tmpl};
        for (int n = 0; n < 2; n++) {
                if (!names[n])
                        continue;
                /* instance-wide .wants of a template (foo@.service.wants) apply too, but
                 * only the unit's own directory is scanned for plain units */
                for (int k = 0; k < 2; k++) {
                        for (size_t i = 0; i < m->unit_dirs.n; i++) {
                                char *d = xasprintf("%s/%s%s", m->unit_dirs.v[i], names[n], kinds[k].suffix);
                                strv_t ents = {0};
                                if (list_dir(d, &ents) == 0) {
                                        for (size_t e = 0; e < ents.n; e++) {
                                                if (!unit_name_valid(ents.v[e]))
                                                        continue;
                                                unit_type_t t;
                                                if (unit_type_from_name(ents.v[e], &t) < 0)
                                                        continue;
                                                if (!strv_contains(&u->dep_names[kinds[k].dep], ents.v[e]))
                                                        strv_pushd(&u->dep_names[kinds[k].dep], ents.v[e]);
                                        }
                                }
                                strv_clear(&ents);
                                free(d);
                        }
                }
        }
        free(tmpl);
}

static void unit_link_deps(manager_t *m, unit_t *u);

/* Everything that turns a stub into a loaded unit: file, drop-ins, deps. */
static void unit_populate(manager_t *m, unit_t *u)
{
        char *path, *alias;
        frag_kind_t k = find_fragment(m, u->name, &path, &alias);
        char *tmpl = NULL;

        if (k == FRAG_ALIAS) {
                /* A reload meets an alias only if the file changed under a running
                 * serviced; the unit keeps its name and reports it. */
                u->load = LOAD_ERROR;
                u->load_error = xasprintf("%s is now an alias of %s (reload the daemon)", u->name, alias);
                free(path);
                free(alias);
                return;
        }
        if (k == FRAG_NONE && strchr(u->name, '@') && !u->is_template) {
                tmpl = template_name_of(u->name);
                if (tmpl) {
                        k = find_fragment(m, tmpl, &path, &alias);
                        if (k == FRAG_ALIAS) {
                                free(path);
                                free(alias);
                                k = FRAG_NONE;
                        }
                }
        }
        if (k == FRAG_NONE) {
                u->load = LOAD_NOT_FOUND;
                free(tmpl);
                return;
        }
        if (k == FRAG_MASKED) {
                u->load = LOAD_MASKED;
                u->fragment_path = path;
                free(tmpl);
                return;
        }

        u->fragment_path = path;
        u->load = LOAD_LOADED;
        int r = parse_file(m, u, path);
        if (r < 0) {
                u->load = LOAD_ERROR;
                u->load_error = xasprintf("cannot read %s: %s", path, strerror(-r));
                free(tmpl);
                return;
        }

        strv_t drops = {0};
        collect_dropins(m, u->name, &drops);
        if (tmpl)
                collect_dropins(m, tmpl, &drops);
        for (size_t i = 0; i < drops.n; i++) {
                if (parse_file(m, u, drops.v[i]) == 0)
                        strv_pushd(&u->dropins, drops.v[i]);
        }
        strv_clear(&drops);
        free(tmpl);

        if (u->type == UNIT_SERVICE) {
                char *err = NULL;
                if (!u->is_template && svc_validate(m, u, &err) < 0) {
                        u->load = LOAD_ERROR;
                        u->load_error = err ? err : xstrdup("invalid service");
                        return;
                }
                free(err);
        }
        if (!u->description)
                u->description = xstrdup(u->name);

        scan_dep_dirs(m, u);
        if (!u->is_template)
                unit_link_deps(m, u);
}

static void unit_link_deps(manager_t *m, unit_t *u)
{
        if (u->resolved)
                return;
        u->resolved = true;

        /* The implicit ones: a service comes after (and needs) basic.target
         * unless it opts out; early-boot units say DefaultDependencies=no. */
        if (u->default_deps && u->type == UNIT_SERVICE) {
                if (strcmp(u->name, "basic.target") != 0 && !strv_contains(&u->dep_names[D_REQUIRES], "basic.target"))
                        strv_pushd(&u->dep_names[D_REQUIRES], "basic.target");
                if (!strv_contains(&u->dep_names[D_AFTER], "basic.target"))
                        strv_pushd(&u->dep_names[D_AFTER], "basic.target");
        }

        for (int d = 0; d < D_FORWARD_MAX; d++) {
                for (size_t i = 0; i < u->dep_names[d].n; i++) {
                        const char *dn = u->dep_names[d].v[i];
                        unit_t *b = unit_load(m, dn);
                        if (!b)
                                continue;
                        if (b->is_template) {
                                log_msg(PD_WARN, "%s: dependency %s is a template, ignored", u->name, dn);
                                continue;
                        }
                        if (b->load == LOAD_NOT_FOUND && (d == D_BEFORE || d == D_AFTER || d == D_CONFLICTS || d == D_PART_OF))
                                continue;   /* an ordering against a missing unit is no edge */
                        unit_add_dep(u, (dep_t)d, b);
                        /* A target comes after everything it pulls in. */
                        if (u->type == UNIT_TARGET && (d == D_REQUIRES || d == D_WANTS || d == D_BINDS_TO) &&
                            b->load != LOAD_NOT_FOUND)
                                unit_add_dep(u, D_AFTER, b);
                }
        }
}

unit_t *unit_load(manager_t *m, const char *name)
{
        unit_t *u = unit_find(m, name);
        if (u)
                return u;
        unit_type_t t;
        if (!unit_name_valid(name) || unit_type_from_name(name, &t) < 0) {
                /* a name we cannot even type: a stub reporting the error */
                u = unit_new(m, name, UNIT_SERVICE);
                u->load = LOAD_ERROR;
                u->load_error = xstrdup("unsupported unit type (only .service and .target)");
                return u;
        }

        /* An alias file names another unit: that one is the unit. */
        char *path, *alias;
        frag_kind_t k = find_fragment(m, name, &path, &alias);
        if (k == FRAG_ALIAS) {
                unit_t *canon = unit_load(m, alias);
                if (canon && !strv_contains(&canon->aliases, name) && strcmp(canon->name, name) != 0)
                        strv_pushd(&canon->aliases, name);
                free(path);
                free(alias);
                return canon;
        }
        free(path);

        u = unit_new(m, name, t);
        unit_populate(m, u);
        return u;
}

void unit_unload_config(manager_t *m, unit_t *u)
{
        (void)m;
        free(u->fragment_path);
        u->fragment_path = NULL;
        free(u->load_error);
        u->load_error = NULL;
        strv_clear(&u->dropins);
        free(u->description);
        u->description = NULL;
        for (int d = 0; d < D_FORWARD_MAX; d++)
                strv_clear(&u->dep_names[d]);
        for (int d = 0; d < D_MAX; d++)
                ulist_clear(&u->deps[d]);
        for (size_t i = 0; i < u->n_conds; i++)
                free(u->conds[i].arg);
        free(u->conds);
        u->conds = NULL;
        u->n_conds = 0;
        strv_clear(&u->wanted_by);
        strv_clear(&u->required_by);
        strv_clear(&u->also);
        strv_clear(&u->install_alias);
        free(u->default_instance);
        u->default_instance = NULL;
        u->default_deps = true;
        u->allow_isolate = u->ignore_on_isolate = false;
        u->refuse_manual_start = u->refuse_manual_stop = false;
        u->sl_burst = m->def_sl_burst;
        u->sl_interval_ms = m->def_sl_interval;
        u->sl_set = false;
        u->resolved = false;
        u->n_warnings = 0;
        u->load = LOAD_STUB;
        if (u->svc) {
                svc_free_cfg(&u->svc->cfg);
                svc_cfg_defaults(m, &u->svc->cfg);
        }
}

int unit_reload_all(manager_t *m)
{
        /* Drop every edge first (they are redrawn from the files), then reload
         * each unit; units that appear on the way are loaded by the linking. */
        for (size_t i = 0; i < m->n_units; i++)
                unit_unload_config(m, m->units[i]);
        size_t n = m->n_units;
        for (size_t i = 0; i < n; i++)
                unit_populate(m, m->units[i]);
        return 0;
}

void unit_load_all_files(manager_t *m)
{
        strv_t names = {0};
        for (size_t i = 0; i < m->unit_dirs.n; i++) {
                strv_t ents = {0};
                if (list_dir(m->unit_dirs.v[i], &ents) == 0) {
                        for (size_t e = 0; e < ents.n; e++) {
                                unit_type_t t;
                                if (unit_type_from_name(ents.v[e], &t) == 0 && unit_name_valid(ents.v[e]) &&
                                    !strv_contains(&names, ents.v[e]))
                                        strv_pushd(&names, ents.v[e]);
                        }
                }
                strv_clear(&ents);
        }
        for (size_t i = 0; i < names.n; i++) {
                unit_t *u = unit_load(m, names.v[i]);
                (void)u;
        }
        strv_clear(&names);
}

/* ---------------------------------------------------------- conditions */

static bool cmdline_has(manager_t *m, const char *arg)
{
        bool has_eq = strchr(arg, '=') != NULL;
        size_t al = strlen(arg);
        for (size_t i = 0; i < m->cmdline.n; i++) {
                const char *w = m->cmdline.v[i];
                if (strcmp(w, arg) == 0)
                        return true;
                if (!has_eq && strncmp(w, arg, al) == 0 && w[al] == '=')
                        return true;
        }
        return false;
}

static bool cond_holds(manager_t *m, const cond_t *c)
{
        bool r = false;
        switch (c->kind) {
        case COND_PATH_EXISTS: r = path_exists(c->arg); break;
        case COND_PATH_IS_DIR: r = path_is_dir(c->arg); break;
        case COND_FILE_NOT_EMPTY: r = file_nonempty(c->arg); break;
        case COND_FILE_EXEC: r = path_is_exec(c->arg); break;
        case COND_CMDLINE: r = cmdline_has(m, c->arg); break;
        }
        return c->negate ? !r : r;
}

static const char *const cond_names[] = {"PathExists", "PathIsDirectory", "FileNotEmpty", "FileIsExecutable", "KernelCommandLine"};

bool unit_conditions_ok(manager_t *m, unit_t *u, char **why, bool *is_assert)
{
        *why = NULL;
        *is_assert = false;
        for (size_t i = 0; i < u->n_conds; i++) {
                const cond_t *c = &u->conds[i];
                if (cond_holds(m, c))
                        continue;
                *is_assert = c->assertion;
                *why = xasprintf("%s%s=%s%s failed", c->assertion ? "Assert" : "Condition", cond_names[c->kind],
                        c->negate ? "!" : "", c->arg);
                return false;
        }
        return true;
}

/* ---------------------------------------------------------- state names */

active_state_t unit_active_state(const unit_t *u)
{
        return u->active;
}

const char *unit_sub_state(const unit_t *u)
{
        if (u->type == UNIT_SERVICE)
                return svc_state_name(u->svc->rt.state);
        return u->active == ACTIVE_ACTIVE ? "active" : "dead";
}

/* ----------------------------------------------------------- enablement */

static bool link_points_to(const char *link, const char *target)
{
        char buf[512];
        ssize_t n = readlink(link, buf, sizeof(buf) - 1);
        if (n < 0)
                return false;
        buf[n] = 0;
        return strcmp(buf, target) == 0;
}

/* Is a link called `name` in some <target>.wants / .requires directory of
 * `dir`?  Returns the first path found. */
static char *find_enable_link(const char *dir, const char *name)
{
        strv_t ents = {0};
        char *found = NULL;
        if (list_dir(dir, &ents) < 0)
                return NULL;
        for (size_t i = 0; i < ents.n && !found; i++) {
                if (!str_suffix(ents.v[i], ".wants") && !str_suffix(ents.v[i], ".requires"))
                        continue;
                char *p = xasprintf("%s/%s/%s", dir, ents.v[i], name);
                struct stat st;
                if (lstat(p, &st) == 0 && S_ISLNK(st.st_mode))
                        found = p;
                else
                        free(p);
        }
        strv_clear(&ents);
        return found;
}

const char *unit_file_state(manager_t *m, unit_t *u)
{
        if (u->load == LOAD_MASKED)
                return "masked";
        if (u->load != LOAD_LOADED)
                return "-";
        if (u->type == UNIT_TARGET && !u->wanted_by.n && !u->required_by.n)
                return "static";
        if (!u->wanted_by.n && !u->required_by.n && !u->install_alias.n && !u->also.n)
                return "static";
        for (size_t i = 0; i < m->unit_dirs.n; i++) {
                char *l = find_enable_link(m->unit_dirs.v[i], u->name);
                if (l) {
                        free(l);
                        return i == 0 ? "enabled" : "enabled-vendor";
                }
        }
        return "disabled";
}

static int make_link(const char *target, const char *link, sb_t *out, bool *changed)
{
        struct stat st;
        if (lstat(link, &st) == 0) {
                if (S_ISLNK(st.st_mode) && link_points_to(link, target))
                        return 0;
                if (!S_ISLNK(st.st_mode)) {
                        sb_printf(out, "Failed to create %s: a file is in the way\n", link);
                        return -EEXIST;
                }
                unlink(link);
        }
        if (symlink(target, link) < 0) {
                sb_printf(out, "Failed to create symlink %s: %s\n", link, strerror(errno));
                return -errno;
        }
        sb_printf(out, "Created symlink %s -> %s.\n", link, target);
        *changed = true;
        return 0;
}

static int enable_rec(manager_t *m, unit_t *u, sb_t *out, bool *changed, int depth)
{
        if (depth > 4)
                return 0;
        if (u->load != LOAD_LOADED) {
                sb_printf(out, "Failed to enable %s: %s\n", u->name,
                        u->load == LOAD_MASKED ? "unit is masked" : "no such unit file");
                return -ENOENT;
        }
        if (u->is_template && u->default_instance) {
                char *pre = name_prefix(u);
                char *n = xasprintf("%s@%s.%s", pre, u->default_instance, unit_type_name(u->type));
                free(pre);
                unit_t *inst = unit_load(m, n);
                free(n);
                return inst ? enable_rec(m, inst, out, changed, depth + 1) : -ENOENT;
        }
        if (u->is_template) {
                sb_printf(out, "%s is a template: enable an instance, e.g. %.*s%s\n", u->name,
                        (int)(strchr(u->name, '@') - u->name + 1), u->name, "tty1.service");
                return -EINVAL;
        }
        if (!u->wanted_by.n && !u->required_by.n && !u->install_alias.n && !u->also.n) {
                sb_printf(out, "%s has no [Install] section (WantedBy=, RequiredBy=, Alias=): nothing to enable\n", u->name);
                return -EINVAL;
        }
        if (mkdir_p(m->persist_dir, 0755) < 0) {
                sb_printf(out, "Cannot create %s: %s\n", m->persist_dir, strerror(errno));
                return -errno;
        }
        int rc = 0;
        for (int pass = 0; pass < 2; pass++) {
                strv_t *l = pass ? &u->required_by : &u->wanted_by;
                for (size_t i = 0; i < l->n; i++) {
                        char *dir = xasprintf("%s/%s.%s", m->persist_dir, l->v[i], pass ? "requires" : "wants");
                        if (mkdir_p(dir, 0755) < 0) {
                                sb_printf(out, "Cannot create %s: %s\n", dir, strerror(errno));
                                rc = -errno;
                                free(dir);
                                continue;
                        }
                        char *link = xasprintf("%s/%s", dir, u->name);
                        int r = make_link(u->fragment_path, link, out, changed);
                        if (r < 0)
                                rc = r;
                        free(link);
                        free(dir);
                }
        }
        for (size_t i = 0; i < u->install_alias.n; i++) {
                char *link = xasprintf("%s/%s", m->persist_dir, u->install_alias.v[i]);
                int r = make_link(u->fragment_path, link, out, changed);
                if (r < 0)
                        rc = r;
                free(link);
        }
        for (size_t i = 0; i < u->also.n; i++) {
                unit_t *a = unit_load(m, u->also.v[i]);
                if (a && a != u) {
                        int r = enable_rec(m, a, out, changed, depth + 1);
                        if (r < 0)
                                rc = r;
                }
        }
        return rc;
}

int unit_enable(manager_t *m, unit_t *u, sb_t *out, bool *changed)
{
        return enable_rec(m, u, out, changed, 0);
}

int unit_disable(manager_t *m, unit_t *u, sb_t *out, bool *changed)
{
        strv_t ents = {0};
        int removed = 0;
        if (list_dir(m->persist_dir, &ents) == 0) {
                for (size_t i = 0; i < ents.n; i++) {
                        if (!str_suffix(ents.v[i], ".wants") && !str_suffix(ents.v[i], ".requires"))
                                continue;
                        char *dir = xasprintf("%s/%s", m->persist_dir, ents.v[i]);
                        char *link = xasprintf("%s/%s", dir, u->name);
                        struct stat st;
                        if (lstat(link, &st) == 0 && S_ISLNK(st.st_mode) && unlink(link) == 0) {
                                sb_printf(out, "Removed %s.\n", link);
                                removed++;
                                *changed = true;
                                rmdir(dir);   /* only when empty */
                        }
                        free(link);
                        free(dir);
                }
        }
        strv_clear(&ents);
        for (size_t i = 0; i < u->install_alias.n; i++) {
                char *link = xasprintf("%s/%s", m->persist_dir, u->install_alias.v[i]);
                struct stat st;
                if (lstat(link, &st) == 0 && S_ISLNK(st.st_mode) && unlink(link) == 0) {
                        sb_printf(out, "Removed %s.\n", link);
                        *changed = true;
                        removed++;
                }
                free(link);
        }
        if (!removed) {
                bool vendor = false;
                for (size_t i = 1; i < m->unit_dirs.n; i++) {
                        char *l = find_enable_link(m->unit_dirs.v[i], u->name);
                        if (l) {
                                vendor = true;
                                free(l);
                        }
                }
                if (vendor)
                        sb_printf(out, "%s is enabled by a vendor link; use `mask` to keep it from starting.\n", u->name);
        }
        for (size_t i = 0; i < u->also.n; i++) {
                unit_t *a = unit_find(m, u->also.v[i]);
                if (a && a != u)
                        unit_disable(m, a, out, changed);
        }
        return 0;
}

int unit_mask(manager_t *m, const char *name, bool mask, sb_t *out)
{
        if (!unit_name_valid(name))
                return -EINVAL;
        if (mkdir_p(m->persist_dir, 0755) < 0) {
                sb_printf(out, "Cannot create %s: %s\n", m->persist_dir, strerror(errno));
                return -errno;
        }
        char *link = xasprintf("%s/%s", m->persist_dir, name);
        struct stat st;
        int rc = 0;
        bool exists = lstat(link, &st) == 0;
        if (mask) {
                if (exists && S_ISLNK(st.st_mode) && link_points_to(link, "/dev/null")) {
                        /* already masked */
                } else if (exists) {
                        sb_printf(out, "Failed to mask %s: %s already exists\n", name, link);
                        rc = -EEXIST;
                } else if (symlink("/dev/null", link) < 0) {
                        sb_printf(out, "Failed to mask %s: %s\n", name, strerror(errno));
                        rc = -errno;
                } else
                        sb_printf(out, "Created symlink %s -> /dev/null.\n", link);
        } else {
                if (exists && S_ISLNK(st.st_mode) && link_points_to(link, "/dev/null")) {
                        unlink(link);
                        sb_printf(out, "Removed %s.\n", link);
                }
        }
        free(link);
        return rc;
}

/* ----------------------------------------------------------- --check */

int unit_check_file(manager_t *m, const char *path)
{
        const char *base = path_base(path);
        unit_type_t t;
        if (!unit_name_valid(base) || unit_type_from_name(base, &t) < 0) {
                log_msg(PD_ERR, "%s: not a .service or .target file name", path);
                return 1;
        }
        /* A pointer file (another unit's name on its first line) is an
         * alias, not an INI unit: nothing else to lint in it. */
        char *alias = NULL;
        if (pointer_file_alias(path, base, &alias) == FRAG_ALIAS) {
                log_msg(PD_INFO, "%s: pointer file, alias of %s", path, alias);
                free(alias);
                return 0;
        }
        unit_t *u = unit_new(m, base, t);
        int r = parse_file(m, u, path);
        if (r < 0) {
                log_msg(PD_ERR, "%s: %s", path, strerror(-r));
                return 1;
        }
        int problems = u->n_warnings;
        if (t == UNIT_SERVICE && !u->is_template) {
                char *err = NULL;
                if (svc_validate(m, u, &err) < 0) {
                        log_msg(PD_ERR, "%s: %s", path, err ? err : "invalid");
                        problems++;
                }
                free(err);
        }
        return problems;
}
