/* SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * util.c -- allocation, strings, time spans, paths, signals.
 *
 * Everything here is plain POSIX: the same file builds against mlibc on
 * PrismOS and against glibc / musl on the host for the test-suite.
 */
#include "serviced.h"

#include <ctype.h>
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

/* ------------------------------------------------------------ memory */

static void oom(void)
{
        static const char msg[] = "serviced: out of memory\n";
        ssize_t r = write(2, msg, sizeof(msg) - 1);
        (void)r;
        _exit(70);
}

void *xmalloc(size_t n)
{
        void *p = malloc(n ? n : 1);
        if (!p)
                oom();
        return p;
}

void *xcalloc(size_t n, size_t sz)
{
        void *p = calloc(n ? n : 1, sz ? sz : 1);
        if (!p)
                oom();
        return p;
}

void *xrealloc(void *p, size_t n)
{
        void *q = realloc(p, n ? n : 1);
        if (!q)
                oom();
        return q;
}

char *xstrdup(const char *s)
{
        size_t n = strlen(s);
        char *p = xmalloc(n + 1);
        memcpy(p, s, n + 1);
        return p;
}

char *xstrndup(const char *s, size_t n)
{
        size_t l = 0;
        while (l < n && s[l])
                l++;
        char *p = xmalloc(l + 1);
        memcpy(p, s, l);
        p[l] = 0;
        return p;
}

char *xvasprintf(const char *fmt, va_list ap)
{
        va_list ap2;
        va_copy(ap2, ap);
        char probe[1];
        int n = vsnprintf(probe, 0, fmt, ap2);
        va_end(ap2);
        if (n < 0)
                return xstrdup("");
        char *p = xmalloc((size_t)n + 1);
        vsnprintf(p, (size_t)n + 1, fmt, ap);
        return p;
}

char *xasprintf(const char *fmt, ...)
{
        va_list ap;
        va_start(ap, fmt);
        char *p = xvasprintf(fmt, ap);
        va_end(ap);
        return p;
}

/* -------------------------------------------------------------- strv */

void strv_push(strv_t *s, char *owned)
{
        s->v = xrealloc(s->v, (s->n + 2) * sizeof(char *));
        s->v[s->n++] = owned;
        s->v[s->n] = NULL;
}

void strv_pushd(strv_t *s, const char *dup)
{
        strv_push(s, xstrdup(dup));
}

void strv_clear(strv_t *s)
{
        for (size_t i = 0; i < s->n; i++)
                free(s->v[i]);
        free(s->v);
        s->v = NULL;
        s->n = 0;
}

bool strv_contains(const strv_t *s, const char *x)
{
        for (size_t i = 0; i < s->n; i++)
                if (strcmp(s->v[i], x) == 0)
                        return true;
        return false;
}

void strv_remove(strv_t *s, const char *x)
{
        size_t j = 0;
        for (size_t i = 0; i < s->n; i++) {
                if (strcmp(s->v[i], x) == 0) {
                        free(s->v[i]);
                        continue;
                }
                s->v[j++] = s->v[i];
        }
        s->n = j;
        if (s->v)
                s->v[j] = NULL;
}

static int cmp_str(const void *a, const void *b)
{
        return strcmp(*(char *const *)a, *(char *const *)b);
}

void strv_sort(strv_t *s)
{
        if (s->n > 1)
                qsort(s->v, s->n, sizeof(char *), cmp_str);
}

/* ---------------------------------------------------------------- sb */

void sb_init(sb_t *b)
{
        b->s = NULL;
        b->len = b->cap = 0;
}

static void sb_reserve(sb_t *b, size_t extra)
{
        if (b->len + extra + 1 <= b->cap)
                return;
        size_t nc = b->cap ? b->cap : 64;
        while (nc < b->len + extra + 1)
                nc *= 2;
        b->s = xrealloc(b->s, nc);
        b->cap = nc;
}

void sb_putn(sb_t *b, const char *s, size_t n)
{
        sb_reserve(b, n);
        memcpy(b->s + b->len, s, n);
        b->len += n;
        b->s[b->len] = 0;
}

void sb_putc(sb_t *b, char c)
{
        sb_putn(b, &c, 1);
}

void sb_puts(sb_t *b, const char *s)
{
        sb_putn(b, s, strlen(s));
}

void sb_printf(sb_t *b, const char *fmt, ...)
{
        va_list ap;
        va_start(ap, fmt);
        char *p = xvasprintf(fmt, ap);
        va_end(ap);
        sb_puts(b, p);
        free(p);
}

char *sb_take(sb_t *b)
{
        if (!b->s)
                return xstrdup("");
        char *p = b->s;
        b->s = NULL;
        b->len = b->cap = 0;
        return p;
}

void sb_free(sb_t *b)
{
        free(b->s);
        sb_init(b);
}

/* -------------------------------------------------------------- time */

uint64_t now_ms(void)
{
        struct timespec ts;
        clock_gettime(CLOCK_MONOTONIC, &ts);
        return (uint64_t)ts.tv_sec * 1000u + (uint64_t)ts.tv_nsec / 1000000u;
}

int64_t now_real_s(void)
{
        struct timespec ts;
        clock_gettime(CLOCK_REALTIME, &ts);
        return (int64_t)ts.tv_sec;
}

char *fmt_span(uint64_t ms)
{
        if (ms == MS_INFINITY)
                return xstrdup("infinity");
        if (ms < 1000)
                return xasprintf("%llums", (unsigned long long)ms);
        if (ms < 60 * 1000)
                return xasprintf("%llu.%03llus", (unsigned long long)(ms / 1000),
                        (unsigned long long)(ms % 1000));
        uint64_t s = ms / 1000;
        if (s < 3600)
                return xasprintf("%llumin %llus", (unsigned long long)(s / 60),
                        (unsigned long long)(s % 60));
        return xasprintf("%lluh %llumin", (unsigned long long)(s / 3600),
                (unsigned long long)((s % 3600) / 60));
}

/* "Fri 2026-12-18 10:00:01 UTC; 5s ago", or the uptime spelling while the
 * clock still reads before 2020 (no RTC set yet). */
char *fmt_since(uint64_t mono)
{
        uint64_t now = now_ms();
        uint64_t ago = now >= mono ? now - mono : 0;
        char *a = fmt_span(ago / 1000 * 1000);
        if (ago < 1000) {
                free(a);
                a = xstrdup("less than a second");
        }
        int64_t real = now_real_s() - (int64_t)(ago / 1000);
        char *out;
        if (real > 1577836800) {
                time_t t = (time_t)real;
                struct tm tm;
                char buf[64] = "?";
                if (gmtime_r(&t, &tm))
                        strftime(buf, sizeof(buf), "%a %Y-%m-%d %H:%M:%S UTC", &tm);
                out = xasprintf("%s; %s ago", buf, a);
        } else {
                char *up = fmt_span(mono);
                out = xasprintf("T+%s; %s ago", up, a);
                free(up);
        }
        free(a);
        return out;
}

/* -------------------------------------------------------------- files */

char *read_file(const char *path, size_t max, size_t *len)
{
        int fd = open(path, O_RDONLY);
        if (fd < 0)
                return NULL;
        size_t cap = 4096, n = 0;
        char *buf = xmalloc(cap);
        for (;;) {
                if (n + 1 >= cap) {
                        if (cap >= max + 1)
                                break;
                        cap *= 2;
                        buf = xrealloc(buf, cap);
                }
                ssize_t r = read(fd, buf + n, cap - n - 1);
                if (r < 0) {
                        if (errno == EINTR)
                                continue;
                        free(buf);
                        close(fd);
                        return NULL;
                }
                if (r == 0)
                        break;
                n += (size_t)r;
                if (n >= max)
                        break;
        }
        close(fd);
        buf[n] = 0;
        if (len)
                *len = n;
        return buf;
}

int mkdir_p(const char *path, mode_t mode)
{
        char *p = xstrdup(path);
        for (char *q = p + 1; *q; q++) {
                if (*q != '/')
                        continue;
                *q = 0;
                if (mkdir(p, mode) < 0 && errno != EEXIST) {
                        int e = errno;
                        free(p);
                        errno = e;
                        return -1;
                }
                *q = '/';
        }
        int r = mkdir(p, mode);
        int e = errno;
        free(p);
        if (r < 0 && e != EEXIST) {
                errno = e;
                return -1;
        }
        return 0;
}

bool path_exists(const char *p)
{
        struct stat st;
        return stat(p, &st) == 0;
}

bool path_is_dir(const char *p)
{
        struct stat st;
        return stat(p, &st) == 0 && S_ISDIR(st.st_mode);
}

bool path_is_exec(const char *p)
{
        struct stat st;
        return stat(p, &st) == 0 && S_ISREG(st.st_mode) && (st.st_mode & 0111);
}

bool file_nonempty(const char *p)
{
        struct stat st;
        return stat(p, &st) == 0 && st.st_size > 0;
}

const char *path_base(const char *p)
{
        const char *s = strrchr(p, '/');
        return s ? s + 1 : p;
}

void set_cloexec(int fd)
{
        int f = fcntl(fd, F_GETFD);
        if (f >= 0)
                fcntl(fd, F_SETFD, f | FD_CLOEXEC);
}

void set_nonblock(int fd)
{
        int f = fcntl(fd, F_GETFL);
        if (f >= 0)
                fcntl(fd, F_SETFL, f | O_NONBLOCK);
}

/* ------------------------------------------------------------ parsing */

char *str_strip(char *s)
{
        while (*s && isspace((unsigned char)*s))
                s++;
        size_t n = strlen(s);
        while (n && isspace((unsigned char)s[n - 1]))
                s[--n] = 0;
        return s;
}

bool str_prefix(const char *s, const char *p)
{
        return strncmp(s, p, strlen(p)) == 0;
}

bool str_suffix(const char *s, const char *p)
{
        size_t a = strlen(s), b = strlen(p);
        return a >= b && strcmp(s + a - b, p) == 0;
}

int parse_bool(const char *s, bool *out)
{
        static const char *const yes[] = {"1", "yes", "y", "true", "t", "on", NULL};
        static const char *const no[] = {"0", "no", "n", "false", "f", "off", NULL};
        for (int i = 0; yes[i]; i++)
                if (strcasecmp(s, yes[i]) == 0) {
                        *out = true;
                        return 0;
                }
        for (int i = 0; no[i]; i++)
                if (strcasecmp(s, no[i]) == 0) {
                        *out = false;
                        return 0;
                }
        return -EINVAL;
}

int parse_u64(const char *s, uint64_t *out)
{
        if (!*s || !isdigit((unsigned char)*s))
                return -EINVAL;
        char *end;
        errno = 0;
        unsigned long long v = strtoull(s, &end, 10);
        if (errno || *end)
                return -EINVAL;
        *out = v;
        return 0;
}

/* "100", "64K", "2M", "1G", "infinity" */
int parse_size(const char *s, uint64_t *out)
{
        if (strcmp(s, "infinity") == 0) {
                *out = UINT64_MAX;
                return 0;
        }
        if (!isdigit((unsigned char)*s))
                return -EINVAL;
        char *end;
        errno = 0;
        unsigned long long v = strtoull(s, &end, 10);
        if (errno)
                return -EINVAL;
        uint64_t mul = 1;
        if (*end) {
                if (end[1])
                        return -EINVAL;
                switch (*end) {
                case 'K': case 'k': mul = 1024; break;
                case 'M': case 'm': mul = 1024 * 1024; break;
                case 'G': case 'g': mul = 1024ull * 1024 * 1024; break;
                default: return -EINVAL;
                }
        }
        *out = v * mul;
        return 0;
}

/* systemd's time spans: "5", "5s", "90 s", "1min 30s", "100ms", "infinity".
 * A bare number is in seconds.  The result is in milliseconds. */
int parse_span_ms(const char *s, uint64_t *out)
{
        while (isspace((unsigned char)*s))
                s++;
        if (!*s)
                return -EINVAL;
        if (strcmp(s, "infinity") == 0) {
                *out = MS_INFINITY;
                return 0;
        }
        uint64_t total = 0;
        bool any = false;
        while (*s) {
                if (!isdigit((unsigned char)*s))
                        return -EINVAL;
                char *end;
                errno = 0;
                unsigned long long v = strtoull(s, &end, 10);
                if (errno)
                        return -EINVAL;
                s = end;
                while (isspace((unsigned char)*s))
                        s++;
                char unit[16];
                size_t n = 0;
                while (isalpha((unsigned char)*s) && n < sizeof(unit) - 1)
                        unit[n++] = *s++;
                unit[n] = 0;
                uint64_t mul;
                if (!n || !strcmp(unit, "s") || !strcmp(unit, "sec") || !strcmp(unit, "second") || !strcmp(unit, "seconds"))
                        mul = 1000;
                else if (!strcmp(unit, "ms") || !strcmp(unit, "msec"))
                        mul = 1;
                else if (!strcmp(unit, "us") || !strcmp(unit, "usec"))
                        mul = 0;
                else if (!strcmp(unit, "m") || !strcmp(unit, "min") || !strcmp(unit, "minute") || !strcmp(unit, "minutes"))
                        mul = 60 * 1000;
                else if (!strcmp(unit, "h") || !strcmp(unit, "hr") || !strcmp(unit, "hour") || !strcmp(unit, "hours"))
                        mul = 3600 * 1000;
                else if (!strcmp(unit, "d") || !strcmp(unit, "day") || !strcmp(unit, "days"))
                        mul = 86400 * 1000;
                else if (!strcmp(unit, "w") || !strcmp(unit, "week") || !strcmp(unit, "weeks"))
                        mul = 7 * 86400 * 1000;
                else
                        return -EINVAL;
                total += v * mul;
                any = true;
                while (isspace((unsigned char)*s))
                        s++;
        }
        if (!any)
                return -EINVAL;
        *out = total;
        return 0;
}

/* Words as a shell-ish tokenizer wants them: blanks separate, '...' is
 * literal, "..." honours \\ \" \n \t, a lone backslash escapes the next
 * character.  No expansion happens here. */
int split_words(const char *s, strv_t *out)
{
        while (*s) {
                while (isspace((unsigned char)*s))
                        s++;
                if (!*s)
                        break;
                sb_t w;
                sb_init(&w);
                bool have = false;
                while (*s && !isspace((unsigned char)*s)) {
                        have = true;
                        if (*s == '\'') {
                                s++;
                                while (*s && *s != '\'')
                                        sb_putc(&w, *s++);
                                if (*s != '\'') {
                                        sb_free(&w);
                                        return -EINVAL;
                                }
                                s++;
                        } else if (*s == '"') {
                                s++;
                                while (*s && *s != '"') {
                                        if (*s == '\\' && s[1]) {
                                                s++;
                                                switch (*s) {
                                                case 'n': sb_putc(&w, '\n'); break;
                                                case 't': sb_putc(&w, '\t'); break;
                                                case '\\': case '"': case '\'': case '$': sb_putc(&w, *s); break;
                                                default: sb_putc(&w, '\\'); sb_putc(&w, *s); break;
                                                }
                                                s++;
                                        } else {
                                                sb_putc(&w, *s++);
                                        }
                                }
                                if (*s != '"') {
                                        sb_free(&w);
                                        return -EINVAL;
                                }
                                s++;
                        } else if (*s == '\\') {
                                s++;
                                if (!*s) {
                                        sb_free(&w);
                                        return -EINVAL;
                                }
                                sb_putc(&w, *s++);
                        } else {
                                sb_putc(&w, *s++);
                        }
                }
                if (have)
                        strv_push(out, sb_take(&w));
                else
                        sb_free(&w);
        }
        return 0;
}

/* systemd's unit-name escaping, undone: '-' is '/', \xNN is the byte. */
char *unescape_name(const char *s)
{
        sb_t b;
        sb_init(&b);
        for (; *s; s++) {
                if (*s == '-') {
                        sb_putc(&b, '/');
                } else if (s[0] == '\\' && s[1] == 'x' && isxdigit((unsigned char)s[2]) && isxdigit((unsigned char)s[3])) {
                        char hex[3] = {s[2], s[3], 0};
                        sb_putc(&b, (char)strtol(hex, NULL, 16));
                        s += 3;
                } else {
                        sb_putc(&b, *s);
                }
        }
        return sb_take(&b);
}

bool unit_name_valid(const char *n)
{
        size_t l = strlen(n);
        if (l == 0 || l > 255)
                return false;
        for (const char *p = n; *p; p++) {
                if (!isalnum((unsigned char)*p) && !strchr(":_.\\@-", *p))
                        return false;
        }
        return n[0] != '.';
}

/* ------------------------------------------------------------ signals */

static const struct {
        const char *name;
        int sig;
} sig_table[] = {
        {"HUP", SIGHUP}, {"INT", SIGINT}, {"QUIT", SIGQUIT}, {"ILL", SIGILL},
        {"ABRT", SIGABRT}, {"FPE", SIGFPE}, {"KILL", SIGKILL}, {"SEGV", SIGSEGV},
        {"PIPE", SIGPIPE}, {"ALRM", SIGALRM}, {"TERM", SIGTERM}, {"USR1", SIGUSR1},
        {"USR2", SIGUSR2}, {"CHLD", SIGCHLD}, {"CONT", SIGCONT}, {"STOP", SIGSTOP},
        {"TSTP", SIGTSTP}, {"TTIN", SIGTTIN}, {"TTOU", SIGTTOU}, {"BUS", SIGBUS},
        {NULL, 0},
};

const char *signal_name(int sig)
{
        static char buf[16];
        for (int i = 0; sig_table[i].name; i++)
                if (sig_table[i].sig == sig)
                        return sig_table[i].name;
        snprintf(buf, sizeof(buf), "%d", sig);
        return buf;
}

int signal_from_name(const char *s)
{
        if (str_prefix(s, "SIG"))
                s += 3;
        if (isdigit((unsigned char)*s)) {
                char *end;
                long v = strtol(s, &end, 10);
                return (*end || v <= 0 || v > 64) ? -1 : (int)v;
        }
        for (int i = 0; sig_table[i].name; i++)
                if (strcmp(sig_table[i].name, s) == 0)
                        return sig_table[i].sig;
        return -1;
}
