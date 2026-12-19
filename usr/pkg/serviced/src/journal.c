/* SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * journal.c -- the log of the service manager.
 *
 * Every line a service writes on a journal-bound stdout / stderr, and every
 * message of serviced itself, lands in a ring of the last N entries (served by
 * `service journal` and shown under `service status`).  With
 * JournalFile= in serviced.conf the lines are also appended to a text file.
 */
#include "serviced.h"

#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#define FILE_MAX_BYTES (1024 * 1024)

void journal_init(manager_t *m)
{
        journal_t *j = &m->journal;
        j->cap = m->journal_entries ? m->journal_entries : 2048;
        j->e = xcalloc(j->cap, sizeof(jentry_t));
        j->head = j->count = 0;
        j->next_seq = 1;
        j->fd = -1;
        j->file_max = FILE_MAX_BYTES;
        if (m->log_file) {
                j->file = xstrdup(m->log_file);
                j->fd = open(j->file, O_WRONLY | O_CREAT | O_APPEND, 0640);
                if (j->fd >= 0)
                        set_cloexec(j->fd);
        }
}

static void entry_free(jentry_t *e)
{
        free(e->unit);
        free(e->ident);
        free(e->msg);
        memset(e, 0, sizeof(*e));
}

void journal_close(manager_t *m)
{
        journal_t *j = &m->journal;
        for (size_t i = 0; i < j->cap; i++)
                entry_free(&j->e[i]);
        free(j->e);
        free(j->file);
        if (j->fd >= 0)
                close(j->fd);
        memset(j, 0, sizeof(*j));
        j->fd = -1;
}

const jentry_t *journal_get(const journal_t *j, size_t i)
{
        if (i >= j->count)
                return NULL;
        return &j->e[(j->head + i) % j->cap];
}

void journal_format(const jentry_t *e, sb_t *out, bool color)
{
        char ts[40];
        if (e->real_s > 1577836800) {
                time_t t = (time_t)e->real_s;
                struct tm tm;
                if (gmtime_r(&t, &tm))
                        strftime(ts, sizeof(ts), "%b %d %H:%M:%S", &tm);
                else
                        snprintf(ts, sizeof(ts), "?");
        } else {
                snprintf(ts, sizeof(ts), "[%5llu.%03llu]", (unsigned long long)(e->mono_ms / 1000),
                        (unsigned long long)(e->mono_ms % 1000));
        }
        const char *c0 = "", *c1 = "";
        if (color) {
                c1 = C_RESET;
                if (e->prio <= PD_ERR) c0 = C_LRED;
                else if (e->prio == PD_WARN) c0 = C_LYELLOW;
                else if (e->prio == PD_NOTICE) c0 = C_WHITE;
                else if (e->prio >= PD_DEBUG) c0 = C_DIM;
        }
        sb_printf(out, "%s%s %s[%s]: %s%s\n", c0, ts, e->ident ? e->ident : "?", e->unit ? e->unit : "-", e->msg, c1);
}

void journal_add(manager_t *m, const char *unit, int prio, const char *ident, const char *msg, bool to_console)
{
        journal_t *j = &m->journal;
        if (!j->e)
                return;
        size_t slot;
        if (j->count < j->cap) {
                slot = (j->head + j->count) % j->cap;
                j->count++;
        } else {
                slot = j->head;
                j->head = (j->head + 1) % j->cap;
                entry_free(&j->e[slot]);
        }
        jentry_t *e = &j->e[slot];
        e->seq = j->next_seq++;
        e->mono_ms = now_ms();
        e->real_s = now_real_s();
        e->unit = xstrdup(unit ? unit : "-");
        e->ident = xstrdup(ident ? ident : "serviced");
        e->prio = prio;
        e->msg = xstrdup(msg);

        if (j->fd >= 0) {
                sb_t b;
                sb_init(&b);
                journal_format(e, &b, false);
                ssize_t r = write(j->fd, b.s, b.len);
                (void)r;
                j->file_bytes += b.len;
                sb_free(&b);
                if (j->file_bytes > j->file_max) {       /* one generation of rotation */
                        close(j->fd);
                        char *old = xasprintf("%s.1", j->file);
                        rename(j->file, old);
                        free(old);
                        j->fd = open(j->file, O_WRONLY | O_CREAT | O_TRUNC, 0640);
                        if (j->fd >= 0)
                                set_cloexec(j->fd);
                        j->file_bytes = 0;
                }
        }
        if (to_console && m->console_log) {
                sb_t b;
                sb_init(&b);
                sb_printf(&b, "%s: %s\n", e->ident, e->msg);
                con_write(m, b.s);
                sb_free(&b);
        }
        ctl_journal_hook(m, e);
}

/* ----------------------------------------------------------- streams */

void journal_stream_add(manager_t *m, logstream_t *s)
{
        set_cloexec(s->fd);
        set_nonblock(s->fd);
        s->next = m->streams;
        m->streams = s;
}

static void flush_line(manager_t *m, logstream_t *s)
{
        if (!s->len)
                return;
        s->buf[s->len] = 0;
        /* a trailing CR and ANSI-free tabs are kept as they come */
        while (s->len && (s->buf[s->len - 1] == '\r'))
                s->buf[--s->len] = 0;
        journal_add(m, s->unit ? s->unit->name : "-", s->prio, s->ident, s->buf, s->to_console);
        s->len = 0;
}

void journal_stream_free(manager_t *m, logstream_t *s)
{
        for (logstream_t **pp = &m->streams; *pp; pp = &(*pp)->next) {
                if (*pp == s) {
                        *pp = s->next;
                        break;
                }
        }
        flush_line(m, s);
        close(s->fd);
        free(s);
}

void journal_stream_read(manager_t *m, logstream_t *s)
{
        char chunk[1024];
        for (int rounds = 0; rounds < 8; rounds++) {
                ssize_t n = read(s->fd, chunk, sizeof(chunk));
                if (n < 0) {
                        if (errno == EINTR)
                                continue;
                        if (errno == EAGAIN)
                                return;
                        journal_stream_free(m, s);
                        return;
                }
                if (n == 0) {
                        journal_stream_free(m, s);
                        return;
                }
                for (ssize_t i = 0; i < n; i++) {
                        char ch = chunk[i];
                        if (ch == '\n' || s->len >= LOG_LINE_MAX - 2) {
                                if (ch != '\n')
                                        s->buf[s->len++] = ch;
                                flush_line(m, s);
                        } else if (ch != 0) {
                                s->buf[s->len++] = ch;
                        }
                }
                if ((size_t)n < sizeof(chunk))
                        return;
        }
}

/* The service is gone: drain what its pipe still holds.  The stream itself
 * closes at EOF, when the last descendant holding the write end exits. */
void journal_streams_for_pid(manager_t *m, pid_t pid)
{
        for (logstream_t *s = m->streams, *next; s; s = next) {
                next = s->next;
                if (s->pid == pid)
                        journal_stream_read(m, s);
        }
}
