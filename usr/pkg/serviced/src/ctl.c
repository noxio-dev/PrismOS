/* SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * ctl.c -- the control socket `service` talks to.
 *
 * Protocol (AF_UNIX, SOCK_STREAM, <runtime>/control): the client sends one
 * line of space-separated words -- a command, "--flags", operands -- and the
 * daemon answers
 *
 *     RC <exit status> LEN <n>\n<n bytes of text>        (the usual case)
 *     RC 0 STREAM\n<text, as it comes, until EOF>        (journal --follow)
 *
 * then closes.  Job commands (start, stop...) answer when their jobs are
 * done, unless --no-block.  Mutating commands need uid 0 (or the daemon's own
 * uid in user mode): SO_PEERCRED says who asks.
 */
#include "serviced.h"

#include <ctype.h>
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <unistd.h>

struct client {
        struct client *next;
        int fd;
        char in[CTL_LINE_MAX];
        size_t in_len;
        sb_t out;
        size_t out_off;
        bool close_after;
        bool executed;
        bool executing;
        int pending, rc;
        sb_t jobtext;
        bool color;
        bool follow;
        char *f_unit;
        int f_prio;
        uid_t uid;
        bool cred_ok;
        uint64_t t_connect;
};

/* ------------------------------------------------------------ plumbing */

client_t *ctl_client_next(const client_t *c) { return c->next; }
int ctl_client_fd(const client_t *c) { return c->fd; }
bool ctl_client_wants_write(const client_t *c) { return c->out_off < c->out.len; }

int ctl_listen(manager_t *m)
{
        int fd = socket(AF_UNIX, SOCK_STREAM, 0);
        if (fd < 0) {
                fprintf(stderr, "serviced: socket: %s\n", strerror(errno));
                return -1;
        }
        struct sockaddr_un sa;
        memset(&sa, 0, sizeof(sa));
        sa.sun_family = AF_UNIX;
        if (strlen(m->sock_path) >= sizeof(sa.sun_path)) {
                fprintf(stderr, "serviced: socket path too long: %s\n", m->sock_path);
                close(fd);
                return -1;
        }
        strcpy(sa.sun_path, m->sock_path);
        unlink(m->sock_path);
        mode_t old = umask(0);
        int r = bind(fd, (struct sockaddr *)&sa, sizeof(sa));
        umask(old);
        if (r < 0 || listen(fd, 8) < 0) {
                fprintf(stderr, "serviced: cannot listen on %s: %s\n", m->sock_path, strerror(errno));
                close(fd);
                return -1;
        }
        chmod(m->sock_path, m->is_pid1 ? 0666 : 0600);
        set_cloexec(fd);
        set_nonblock(fd);
        m->listen_fd = fd;
        return 0;
}

void ctl_close(manager_t *m)
{
        while (m->clients)
                ctl_client_free(m, m->clients);
        if (m->listen_fd >= 0) {
                close(m->listen_fd);
                m->listen_fd = -1;
                unlink(m->sock_path);
        }
}

void ctl_client_free(manager_t *m, client_t *c)
{
        for (client_t **pp = &m->clients; *pp; pp = &(*pp)->next)
                if (*pp == c) {
                        *pp = c->next;
                        break;
                }
        job_drop_client(m, c);
        m->n_clients--;
        close(c->fd);
        sb_free(&c->out);
        sb_free(&c->jobtext);
        free(c->f_unit);
        free(c);
}

void ctl_accept(manager_t *m)
{
        for (;;) {
                int fd = accept(m->listen_fd, NULL, NULL);
                if (fd < 0)
                        return;
                if (m->n_clients >= MAX_CLIENTS) {
                        /* make room: drop a client that never finished its request */
                        client_t *victim = NULL;
                        uint64_t now = now_ms();
                        for (client_t *c = m->clients; c; c = c->next)
                                if (!c->executed && now - c->t_connect > 5000)
                                        victim = c;
                        if (!victim) {
                                close(fd);
                                continue;
                        }
                        ctl_client_free(m, victim);
                }
                set_cloexec(fd);
                set_nonblock(fd);
                client_t *c = xcalloc(1, sizeof(*c));
                c->fd = fd;
                c->t_connect = now_ms();
                c->f_prio = PD_DEBUG;
                /* SO_PEERCRED answers pid, uid, gid as three 32-bit values (the Linux
                 * layout; PrismOS' <sys/socket.h> has no struct ucred of its own). */
                struct { int pid; unsigned uid, gid; } cr;
                socklen_t l = sizeof(cr);
                if (getsockopt(fd, SOL_SOCKET, SO_PEERCRED, &cr, &l) == 0 && l >= sizeof(cr)) {
                        c->uid = (uid_t)cr.uid;
                        c->cred_ok = true;
                }
                c->next = m->clients;
                m->clients = c;
                m->n_clients++;
        }
}

static void reply(client_t *c, int rc, const char *body)
{
        size_t n = strlen(body);
        if (n > CTL_OUT_MAX) {
                n = CTL_OUT_MAX;
        }
        sb_printf(&c->out, "RC %d LEN %zu\n", rc, n);
        sb_putn(&c->out, body, n);
        c->close_after = true;
        c->executed = true;
}

void ctl_job_finished(manager_t *m, client_t *c, job_t *j, job_result_t r)
{
        (void)m;
        const char *n = j->unit->name;
        switch (r) {
        case JR_DONE:
        case JR_SKIPPED:
                break;
        case JR_CANCELED:
                sb_printf(&c->jobtext, "Job for %s canceled.\n", n);
                c->rc = 1;
                break;
        case JR_DEPENDENCY:
                sb_printf(&c->jobtext, "A dependency job for %s failed. See 'service journal' for details.\n", n);
                c->rc = 1;
                break;
        default:
                sb_printf(&c->jobtext, "Job for %s failed. See 'service status %s' and 'service journal -u %s' for details.\n", n, n, n);
                c->rc = 1;
                break;
        }
        if (c->pending > 0)
                c->pending--;
        if (c->pending == 0 && !c->executing)
                reply(c, c->rc, c->jobtext.s ? c->jobtext.s : "");
}

void ctl_journal_hook(manager_t *m, const jentry_t *e)
{
        for (client_t *c = m->clients, *next; c; c = next) {
                next = c->next;
                if (!c->follow || e->prio > c->f_prio)
                        continue;
                if (c->f_unit && strcmp(c->f_unit, e->unit ? e->unit : ""))
                        continue;
                journal_format(e, &c->out, c->color);
                if (c->out.len - c->out_off > CTL_OUT_MAX)
                        ctl_client_free(m, c);
        }
}

/* ------------------------------------------------------------- helpers */

static bool glob_match(const char *p, const char *s)
{
        while (*p) {
                if (*p == '*') {
                        while (*p == '*')
                                p++;
                        if (!*p)
                                return true;
                        for (; *s; s++)
                                if (glob_match(p, s))
                                        return true;
                        return false;
                }
                if (!*s || (*p != '?' && *p != *s))
                        return false;
                p++;
                s++;
        }
        return !*s;
}

typedef struct {
        strv_t pos;          /* operands */
        bool no_block, all, failed, reverse, color, follow, full;
        int sig;
        const char *who, *type, *props, *unit;
        int lines;
        int prio;
        const char *mode;
} args_t;

static int parse_args(strv_t *w, args_t *a, sb_t *err)
{
        memset(a, 0, sizeof(*a));
        a->sig = SIGTERM;
        a->lines = -1;
        a->prio = PD_DEBUG;
        for (size_t i = 1; i < w->n; i++) {
                const char *s = w->v[i];
                if (strncmp(s, "--", 2) != 0 || !s[2]) {
                        strv_pushd(&a->pos, s);
                        continue;
                }
                s += 2;
                const char *val = strchr(s, '=');
                size_t kl = val ? (size_t)(val - s) : strlen(s);
                val = val ? val + 1 : "";
#define IS(x) (kl == strlen(x) && !strncmp(s, x, kl))
                if (IS("no-block")) a->no_block = true;
                else if (IS("all")) a->all = true;
                else if (IS("failed")) a->failed = true;
                else if (IS("reverse")) a->reverse = true;
                else if (IS("color")) a->color = true;
                else if (IS("follow")) a->follow = true;
                else if (IS("full")) a->full = true;
                else if (IS("signal")) {
                        a->sig = signal_from_name(val);
                        if (a->sig < 0) { sb_printf(err, "Unknown signal '%s'.\n", val); return -1; }
                } else if (IS("kill-who")) a->who = val;
                else if (IS("type")) a->type = val;
                else if (IS("property")) a->props = val;
                else if (IS("unit")) a->unit = val;
                else if (IS("mode")) a->mode = val;
                else if (IS("lines")) a->lines = atoi(val);
                else if (IS("priority")) {
                        static const char *const pn[] = {"emerg", "alert", "crit", "err", "warning", "notice", "info", "debug"};
                        a->prio = -1;
                        for (int k = 0; k < 8; k++)
                                if (!strcmp(val, pn[k]) || (isdigit((unsigned char)*val) && atoi(val) == k))
                                        a->prio = k;
                        if (a->prio < 0) { sb_printf(err, "Unknown priority '%s'.\n", val); return -1; }
                } else if (IS("now")) strv_pushd(&a->pos, "\1now");
                else { sb_printf(err, "Unknown option --%.*s.\n", (int)kl, s); return -1; }
#undef IS
        }
        return 0;
}

static char *norm_name(const char *n)
{
        if (str_suffix(n, ".service") || str_suffix(n, ".target"))
                return xstrdup(n);
        return xasprintf("%s.service", n);
}

static unit_t *get_unit(manager_t *m, const char *arg)
{
        char *n = norm_name(arg);
        unit_t *u = unit_load(m, n);
        free(n);
        return u;
}

static bool is_mutating(const char *cmd)
{
        static const char *const mut[] = {"start", "stop", "restart", "reload", "try-restart", "reload-or-restart",
                "isolate", "enable", "disable", "mask", "unmask", "daemon-reload", "reset-failed", "kill",
                "set-default", "poweroff", "reboot", "halt", "exit", "rescue", "default", NULL};
        for (int i = 0; mut[i]; i++)
                if (!strcmp(cmd, mut[i]))
                        return true;
        return false;
}

static const char *state_color(active_state_t s)
{
        switch (s) {
        case ACTIVE_ACTIVE: case ACTIVE_RELOADING: return C_LGREEN;
        case ACTIVE_FAILED: return C_LRED;
        case ACTIVE_ACTIVATING: case ACTIVE_DEACTIVATING: return C_LYELLOW;
        default: return "";
        }
}

static bool is_down_active(const unit_t *u)
{
        return u->active == ACTIVE_INACTIVE;
}

static const char *load_str(const unit_t *u)
{
        return load_state_name(u->load);
}

/* ------------------------------------------------------- the job commands */

static int cmd_job(manager_t *m, client_t *c, job_type_t type, job_mode_t mode, args_t *a, bool reload_or_restart)
{
        if (!a->pos.n) {
                sb_puts(&c->jobtext, "Too few arguments: a unit name is needed.\n");
                return 1;
        }
        int rc = 0;
        for (size_t i = 0; i < a->pos.n; i++) {
                unit_t *u = get_unit(m, a->pos.v[i]);
                job_type_t t = type;
                if (a->pos.v[i][0] == '\1')
                        continue;
                if (!u || u->load != LOAD_LOADED) {
                        if (type == JOB_STOP || type == JOB_TRY_RESTART) {
                                sb_printf(&c->jobtext, "Failed to %s %s: Unit %s not loaded.\n", job_type_name(type), a->pos.v[i], a->pos.v[i]);
                                rc = 5;
                                continue;
                        }
                }
                if (u && reload_or_restart)
                        t = (u->type == UNIT_SERVICE && u->svc->cfg.exec[EXEC_RELOAD].n && u->active == ACTIVE_ACTIVE)
                                ? JOB_RELOAD : JOB_RESTART;
                if (u && (t == JOB_START || t == JOB_RESTART) && u->refuse_manual_start) {
                        sb_printf(&c->jobtext, "Failed to %s %s: Operation refused, unit may be requested by dependency only (RefuseManualStart=yes).\n", job_type_name(t), u->name);
                        rc = 1;
                        continue;
                }
                if (u && t == JOB_STOP && u->refuse_manual_stop) {
                        sb_printf(&c->jobtext, "Failed to stop %s: Operation refused, unit may be stopped by dependency only (RefuseManualStop=yes).\n", u->name);
                        rc = 1;
                        continue;
                }
                char *err = NULL;
                bool noop;
                job_t *j = manager_add_job(m, t, u, mode, &err, &noop);
                if (err) {
                        sb_printf(&c->jobtext, "Failed to %s %s: %s\n", job_type_name(t), a->pos.v[i], err);
                        free(err);
                        rc = 1;
                        continue;
                }
                if (j && !a->no_block) {
                        job_add_waiter(j, c);
                        c->pending++;
                }
        }
        return rc;
}

static void run_job_command(manager_t *m, client_t *c, job_type_t type, job_mode_t mode, args_t *a, bool ror)
{
        c->executing = true;
        c->rc = cmd_job(m, c, type, mode, a, ror);
        c->executing = false;
        if (c->pending == 0)
                reply(c, c->rc, c->jobtext.s ? c->jobtext.s : "");
}

/* ----------------------------------------------------------- status text */

static void describe_status(manager_t *m, unit_t *u, sb_t *o, bool color, int nlines)
{
        const char *bullet = "*";
        const char *bc = color ? (u->active == ACTIVE_FAILED ? C_LRED : (u->active == ACTIVE_ACTIVE ? C_LGREEN : C_WHITE)) : "";
        const char *rs = color ? C_RESET : "";
        sb_printf(o, "%s%s%s %s", bc, bullet, rs, u->name);
        if (u->description && strcmp(u->description, u->name))
                sb_printf(o, " - %s", u->description);
        sb_putc(o, '\n');
        if (u->load == LOAD_NOT_FOUND) {
                sb_printf(o, "     Loaded: %snot-found%s (Reason: Unit %s not found.)\n", color ? C_LRED : "", rs, u->name);
                sb_printf(o, "     Active: inactive (dead)\n");
                return;
        }
        if (u->load == LOAD_MASKED) {
                sb_printf(o, "     Loaded: %smasked%s (%s)\n     Active: inactive (dead)\n", color ? C_LRED : "", rs, u->fragment_path ? u->fragment_path : "");
                return;
        }
        if (u->load == LOAD_ERROR) {
                sb_printf(o, "     Loaded: %serror%s (Reason: %s)\n     Active: inactive (dead)\n", color ? C_LRED : "", rs, u->load_error ? u->load_error : "?");
                return;
        }
        sb_printf(o, "     Loaded: loaded (%s; %s)\n", u->fragment_path, unit_file_state(m, u));
        for (size_t i = 0; i < u->dropins.n; i++)
                sb_printf(o, "    Drop-In: %s\n", u->dropins.v[i]);

        const char *ac = color ? state_color(u->active) : "";
        char *since = fmt_since(u->active == ACTIVE_ACTIVE ? u->t_active_enter :
                u->active == ACTIVE_FAILED || u->active == ACTIVE_INACTIVE ? (u->t_inactive_enter ? u->t_inactive_enter : m->t_start) : u->t_inactive_exit);
        if (u->svc) {
                svc_rt_t *r = &u->svc->rt;
                sb_printf(o, "     Active: %s%s (%s)%s", ac, active_state_name(u->active), svc_state_name(r->state), rs);
                if (r->state == SVC_FAILED || (r->state == SVC_DEAD && r->result != RES_SUCCESS))
                        sb_printf(o, " (Result: %s)", svc_result_name(r->result));
                sb_printf(o, " since %s\n", since);
                for (int p = 0; p < EXEC_MAX; p++) {
                        const exec_status_t *e = &r->last[p];
                        if (!e->cmd || !e->pid)
                                continue;
                        char d[96];
                        svc_describe_exit(e, d, sizeof(d));
                        sb_printf(o, "    Process: %d %s=%s (%s)\n", (int)e->pid, exec_phase_name((exec_phase_t)p), e->cmd, d);
                }
                if (r->main_pid > 0)
                        sb_printf(o, "   Main PID: %d (%s)\n", (int)r->main_pid, r->last[EXEC_START].cmd ? path_base(r->last[EXEC_START].cmd) : "?");
                if (r->n_restarts)
                        sb_printf(o, "   Restarts: %u\n", r->n_restarts);
                if (r->state == SVC_AUTO_RESTART)
                        sb_printf(o, "    Restart: in %llums\n", (unsigned long long)(r->deadline > now_ms() ? r->deadline - now_ms() : 0));
        } else {
                sb_printf(o, "     Active: %s%s (%s)%s since %s\n", ac, active_state_name(u->active), unit_sub_state(u), rs, since);
        }
        free(since);
        if (u->job)
                sb_printf(o, "        Job: %u %s%s\n", u->job->id, job_type_name(u->job->type), u->job->running ? " (running)" : " (waiting)");

        /* the last log lines of the unit */
        const journal_t *j = &m->journal;
        size_t start = 0, count = 0;
        for (size_t i = 0; i < j->count; i++) {
                const jentry_t *e = journal_get(j, i);
                if (e && !strcmp(e->unit, u->name))
                        count++;
        }
        if (nlines >= 0 && count > (size_t)nlines)
                start = count - (size_t)nlines;
        if (count) {
                sb_putc(o, '\n');
                size_t k = 0;
                for (size_t i = 0; i < j->count; i++) {
                        const jentry_t *e = journal_get(j, i);
                        if (!e || strcmp(e->unit, u->name))
                                continue;
                        if (k++ >= start)
                                journal_format(e, o, color);
                }
        }
}

static void emit_show(manager_t *m, unit_t *u, sb_t *o, const char *only)
{
#define P_STR(k, v) do { if (!only || strstr(only, k)) sb_printf(o, "%s=%s\n", k, (v) ? (v) : ""); } while (0)
#define P_NUM(k, v) do { if (!only || strstr(only, k)) sb_printf(o, "%s=%llu\n", k, (unsigned long long)(v)); } while (0)
        P_STR("Id", u->name);
        sb_t names;
        sb_init(&names);
        sb_puts(&names, u->name);
        for (size_t i = 0; i < u->aliases.n; i++)
                sb_printf(&names, " %s", u->aliases.v[i]);
        P_STR("Names", names.s);
        sb_free(&names);
        P_STR("Description", u->description ? u->description : u->name);
        P_STR("LoadState", load_str(u));
        P_STR("ActiveState", active_state_name(u->active));
        P_STR("SubState", unit_sub_state(u));
        P_STR("FragmentPath", u->fragment_path);
        P_STR("UnitFileState", unit_file_state(m, u));
        P_STR("LoadError", u->load_error);
        P_STR("CanStart", u->load == LOAD_LOADED ? "yes" : "no");
        P_STR("DefaultDependencies", u->default_deps ? "yes" : "no");
        P_NUM("JobId", u->job ? u->job->id : 0);
        P_NUM("ActiveEnterTimestampMonotonic", u->t_active_enter);
        P_NUM("InactiveExitTimestampMonotonic", u->t_inactive_exit);
        P_NUM("StartLimitBurst", u->sl_burst);
        P_NUM("StartLimitIntervalUSec", u->sl_interval_ms == MS_INFINITY ? u->sl_interval_ms : u->sl_interval_ms * 1000);
        for (int d = 0; d < D_MAX; d++) {
                if (d >= D_FORWARD_MAX || d == D_ON_FAILURE) {
                        /* reverse edges and OnFailure are shown too */
                }
                if (!u->deps[d].n)
                        continue;
                if (only && !strstr(only, dep_name((dep_t)d)))
                        continue;
                sb_printf(o, "%s=", dep_name((dep_t)d));
                for (size_t i = 0; i < u->deps[d].n; i++)
                        sb_printf(o, "%s%s", i ? " " : "", u->deps[d].v[i]->name);
                sb_putc(o, '\n');
        }
        if (u->svc) {
                svc_cfg_t *c = &u->svc->cfg;
                svc_rt_t *r = &u->svc->rt;
                P_STR("Type", svc_type_name(c->type));
                P_STR("Restart", svc_restart_name(c->restart));
                P_NUM("RestartUSec", c->restart_ms * 1000);
                P_NUM("TimeoutStartUSec", c->timeout_start_ms == MS_INFINITY ? c->timeout_start_ms : c->timeout_start_ms * 1000);
                P_NUM("TimeoutStopUSec", c->timeout_stop_ms == MS_INFINITY ? c->timeout_stop_ms : c->timeout_stop_ms * 1000);
                P_STR("RemainAfterExit", c->remain_after_exit ? "yes" : "no");
                P_STR("Result", svc_result_name(r->result));
                P_NUM("MainPID", r->main_pid > 0 ? r->main_pid : 0);
                P_NUM("ControlPID", r->control_pid > 0 ? r->control_pid : 0);
                P_NUM("NRestarts", r->n_restarts);
                P_STR("User", c->user);
                P_STR("Group", c->group);
                P_STR("WorkingDirectory", c->workdir);
                P_STR("KillMode", c->kill_mode == KILL_CONTROL_GROUP ? "control-group" : c->kill_mode == KILL_PROCESS ? "process" : c->kill_mode == KILL_MIXED ? "mixed" : "none");
                if (r->last[EXEC_START].valid) {
                        P_NUM("ExecMainStatus", r->last[EXEC_START].status);
                        P_STR("ExecMainCode", r->last[EXEC_START].code == 1 ? "exited" : "killed");
                }
                if (c->exec[EXEC_START].n && (!only || strstr(only, "ExecStart"))) {
                        sb_puts(o, "ExecStart=");
                        for (char **a = c->exec[EXEC_START].v[0].argv; *a; a++)
                                sb_printf(o, "%s%s", a == c->exec[EXEC_START].v[0].argv ? "" : " ", *a);
                        sb_putc(o, '\n');
                }
        }
#undef P_STR
#undef P_NUM
}

/* -------------------------------------------------------- list commands */

static bool type_ok(const args_t *a, const unit_t *u)
{
        return !a->type || !strcmp(a->type, unit_type_name(u->type));
}

static bool pattern_ok(const args_t *a, const unit_t *u)
{
        if (!a->pos.n)
                return true;
        for (size_t i = 0; i < a->pos.n; i++)
                if (glob_match(a->pos.v[i], u->name))
                        return true;
        return false;
}

static int cmp_unit_ptr(const void *x, const void *y)
{
        return strcmp((*(unit_t *const *)x)->name, (*(unit_t *const *)y)->name);
}

static void cmd_list_units(manager_t *m, args_t *a, sb_t *o)
{
        unit_t **v = xmalloc((m->n_units + 1) * sizeof(*v));
        size_t n = 0;
        for (size_t i = 0; i < m->n_units; i++) {
                unit_t *u = m->units[i];
                if (u->is_template || !type_ok(a, u) || !pattern_ok(a, u))
                        continue;
                if (a->failed) {
                        if (u->active != ACTIVE_FAILED)
                                continue;
                } else if (!a->all && (u->load == LOAD_NOT_FOUND || (is_down_active(u) && !u->job)))
                        continue;
                v[n++] = u;
        }
        qsort(v, n, sizeof(*v), cmp_unit_ptr);
        size_t w = 4;
        for (size_t i = 0; i < n; i++)
                if (strlen(v[i]->name) > w)
                        w = strlen(v[i]->name);
        sb_printf(o, "%s%-*s  %-9s %-11s %-12s %s%s\n", a->color ? C_BOLD : "", (int)w + 2, "  UNIT", "LOAD", "ACTIVE", "SUB", "DESCRIPTION", a->color ? C_RESET : "");
        for (size_t i = 0; i < n; i++) {
                unit_t *u = v[i];
                const char *mark = u->active == ACTIVE_FAILED ? "*" : " ";
                sb_printf(o, "%s%s%s %-*s  %-9s %s%-11s%s %-12s %s\n",
                        a->color && u->active == ACTIVE_FAILED ? C_LRED : "", mark, a->color ? C_RESET : "",
                        (int)w, u->name, load_str(u), a->color ? state_color(u->active) : "",
                        active_state_name(u->active), a->color ? C_RESET : "", unit_sub_state(u),
                        u->description ? u->description : "");
        }
        sb_printf(o, "\n%zu units listed.%s\n", n, a->all ? "" : " Pass --all to see inactive units too.");
        free(v);
}

static void cmd_list_unit_files(manager_t *m, args_t *a, sb_t *o)
{
        strv_t names = {0};
        for (size_t d = 0; d < m->unit_dirs.n; d++) {
                DIR *dir = opendir(m->unit_dirs.v[d]);
                if (!dir)
                        continue;
                struct dirent *e;
                while ((e = readdir(dir))) {
                        if (e->d_name[0] == '.' || !(str_suffix(e->d_name, ".service") || str_suffix(e->d_name, ".target")))
                                continue;
                        if (!strv_contains(&names, e->d_name))
                                strv_pushd(&names, e->d_name);
                }
                closedir(dir);
        }
        strv_sort(&names);
        sb_printf(o, "%-40s %s\n", "UNIT FILE", "STATE");
        size_t shown = 0;
        for (size_t i = 0; i < names.n; i++) {
                unit_t *u = unit_load(m, names.v[i]);
                if (!u || (a->type && strcmp(a->type, unit_type_name(u->type))))
                        continue;
                if (a->pos.n) {
                        bool ok = false;
                        for (size_t k = 0; k < a->pos.n; k++)
                                ok |= glob_match(a->pos.v[k], names.v[i]);
                        if (!ok)
                                continue;
                }
                sb_printf(o, "%-40s %s\n", names.v[i], u->is_template && !u->default_instance ? "indirect" : unit_file_state(m, u));
                shown++;
        }
        sb_printf(o, "\n%zu unit files listed.\n", shown);
        strv_clear(&names);
}

static void cmd_list_jobs(manager_t *m, sb_t *o)
{
        sb_printf(o, "%4s %-32s %-13s %s\n", "JOB", "UNIT", "TYPE", "STATE");
        unsigned n = 0;
        for (unsigned id = 1; id <= m->next_job_id; id++)
                for (size_t i = 0; i < m->n_units; i++) {
                        job_t *j = m->units[i]->job;
                        if (j && j->id == id) {
                                sb_printf(o, "%4u %-32s %-13s %s\n", j->id, j->unit->name, job_type_name(j->type), j->running ? "running" : "waiting");
                                n++;
                        }
                }
        sb_printf(o, "\n%u jobs listed.\n", n);
}

static void deptree(manager_t *m, unit_t *u, sb_t *o, const char *prefix, bool reverse, bool all, int depth, strv_t *seen, bool color)
{
        static const dep_t fwd[] = {D_REQUIRES, D_REQUISITE, D_WANTS, D_BINDS_TO};
        static const dep_t bwd[] = {D_REQUIRED_BY, D_REQUISITE_OF, D_WANTED_BY, D_BOUND_BY};
        const dep_t *kinds = reverse ? bwd : fwd;
        unit_t *kids[256];
        size_t n = 0;
        for (int k = 0; k < 4; k++)
                for (size_t i = 0; i < u->deps[kinds[k]].n && n < 256; i++) {
                        unit_t *x = u->deps[kinds[k]].v[i];
                        bool dup = false;
                        for (size_t q = 0; q < n; q++)
                                dup |= kids[q] == x;
                        if (!dup && x->load != LOAD_NOT_FOUND)
                                kids[n++] = x;
                }
        qsort(kids, n, sizeof(kids[0]), cmp_unit_ptr);
        for (size_t i = 0; i < n; i++) {
                unit_t *x = kids[i];
                bool last = i + 1 == n;
                const char *dot = x->active == ACTIVE_ACTIVE ? "*" : x->active == ACTIVE_FAILED ? "x" : "o";
                sb_printf(o, "%s%s%s%s%s %s\n", prefix, last ? "`-" : "|-", color ? state_color(x->active) : "", dot, color ? C_RESET : "", x->name);
                bool expand = (all || x->type == UNIT_TARGET) && depth < 16 && !strv_contains(seen, x->name);
                if (expand) {
                        strv_pushd(seen, x->name);
                        char *np = xasprintf("%s%s", prefix, last ? "  " : "| ");
                        deptree(m, x, o, np, reverse, all, depth + 1, seen, color);
                        free(np);
                }
        }
}

/* ------------------------------------------------------------ analyze */

typedef struct { unit_t *u; uint64_t t; } blame_t;

static int cmp_blame(const void *x, const void *y)
{
        const blame_t *a = x, *b = y;
        return a->t < b->t ? 1 : a->t > b->t ? -1 : 0;
}

static void cmd_analyze(manager_t *m, args_t *a, sb_t *o)
{
        const char *sub = a->pos.n ? a->pos.v[0] : "time";
        if (!strcmp(sub, "time")) {
                if (m->t_boot_done) {
                        char *s = fmt_span(m->t_boot_done - m->t_start);
                        sb_printf(o, "Startup finished in %s (serviced), target %s\n", s, m->startup_target ? m->startup_target->name : "?");
                        free(s);
                } else {
                        sb_puts(o, "Startup is not finished yet.\n");
                }
        } else if (!strcmp(sub, "blame")) {
                blame_t *v = xmalloc((m->n_units + 1) * sizeof(*v));
                size_t n = 0;
                for (size_t i = 0; i < m->n_units; i++) {
                        unit_t *u = m->units[i];
                        if (u->t_active_enter && u->t_inactive_exit && u->t_active_enter >= u->t_inactive_exit)
                                v[n++] = (blame_t){u, u->t_active_enter - u->t_inactive_exit};
                }
                qsort(v, n, sizeof(*v), cmp_blame);
                for (size_t i = 0; i < n; i++) {
                        char *s = fmt_span(v[i].t);
                        sb_printf(o, "%12s %s\n", s, v[i].u->name);
                        free(s);
                }
                if (!n)
                        sb_puts(o, "No unit has finished starting yet.\n");
                free(v);
        } else if (!strcmp(sub, "critical-chain")) {
                unit_t *u = a->pos.n > 1 ? get_unit(m, a->pos.v[1]) : m->startup_target;
                if (!u) {
                        sb_puts(o, "No such unit.\n");
                        return;
                }
                sb_puts(o, "The time after the unit is active or started is printed after the \"@\" character.\n"
                        "The time the unit takes to start is printed after the \"+\" character.\n\n");
                int depth = 0;
                while (u && depth < 20) {
                        char *at = fmt_span(u->t_active_enter > m->t_start ? u->t_active_enter - m->t_start : 0);
                        sb_printf(o, "%*s%s%s @%s", depth * 2, "", depth ? "`-" : "", u->name, at);
                        free(at);
                        if (u->t_inactive_exit && u->t_active_enter >= u->t_inactive_exit && u->type == UNIT_SERVICE) {
                                char *d = fmt_span(u->t_active_enter - u->t_inactive_exit);
                                sb_printf(o, " +%s", d);
                                free(d);
                        }
                        sb_putc(o, '\n');
                        unit_t *best = NULL;
                        for (size_t i = 0; i < u->deps[D_AFTER].n; i++) {
                                unit_t *x = u->deps[D_AFTER].v[i];
                                if (x->t_active_enter && (!best || x->t_active_enter > best->t_active_enter))
                                        best = x;
                        }
                        u = best;
                        depth++;
                }
        } else {
                sb_printf(o, "Unknown analyze command '%s' (time, blame, critical-chain).\n", sub);
        }
}

/* --------------------------------------------------------------- journal */

static void cmd_journal(manager_t *m, client_t *c, args_t *a, sb_t *o)
{
        const journal_t *j = &m->journal;
        char *unit = NULL;
        if (a->unit)
                unit = norm_name(a->unit);
        size_t total = 0;
        for (size_t i = 0; i < j->count; i++) {
                const jentry_t *e = journal_get(j, i);
                if (e && e->prio <= a->prio && (!unit || !strcmp(e->unit, unit) || (!strcmp(a->unit, "serviced") && !strcmp(e->unit, "serviced"))))
                        total++;
        }
        size_t skip = 0;
        if (a->lines >= 0 && total > (size_t)a->lines)
                skip = total - (size_t)a->lines;
        else if (a->lines < 0 && a->follow && total > 10)
                skip = total - 10;
        size_t k = 0;
        for (size_t i = 0; i < j->count; i++) {
                const jentry_t *e = journal_get(j, i);
                if (!e || e->prio > a->prio)
                        continue;
                if (unit && strcmp(e->unit, unit) && !(a->unit && !strcmp(a->unit, "serviced") && !strcmp(e->unit, "serviced")))
                        continue;
                if (k++ >= skip)
                        journal_format(e, o, a->color);
        }
        if (a->follow) {
                c->follow = true;
                c->color = a->color;
                c->f_prio = a->prio;
                free(c->f_unit);
                c->f_unit = unit ? xstrdup(unit) : NULL;
                if (a->unit && !strcmp(a->unit, "serviced")) {
                        free(c->f_unit);
                        c->f_unit = xstrdup("serviced");
                }
        }
        free(unit);
}

/* ---------------------------------------------------------- the dispatcher */

static void after_unit_files_changed(manager_t *m)
{
        unit_reload_all(m);
        unit_load_all_files(m);
}

static void exec_command(manager_t *m, client_t *c, strv_t *w)
{
        const char *cmd = w->v[0];
        sb_t err, o;
        sb_init(&err);
        sb_init(&o);
        args_t a;
        c->color = false;
        if (parse_args(w, &a, &err) < 0) {
                reply(c, 2, err.s ? err.s : "bad arguments\n");
                sb_free(&err);
                strv_clear(&a.pos);
                return;
        }
        c->color = a.color;

        if (is_mutating(cmd)) {
                bool allowed = c->cred_ok ? (c->uid == 0 || c->uid == getuid()) : !m->is_pid1;
                if (!allowed) {
                        reply(c, 1, "Access denied: only root may change the service state.\n");
                        goto out;
                }
        }
        if (m->shutting_down && is_mutating(cmd) && strcmp(cmd, "poweroff") && strcmp(cmd, "reboot") && strcmp(cmd, "halt") && strcmp(cmd, "exit") && strcmp(cmd, "stop")) {
                reply(c, 1, "The system is shutting down.\n");
                goto out;
        }

        int rc = 0;
        if (!strcmp(cmd, "ping")) {
                sb_puts(&o, "pong\n");
        } else if (!strcmp(cmd, "version")) {
                sb_printf(&o, "serviced %s\n", SERVICED_VERSION);
        } else if (!strcmp(cmd, "start")) {
                run_job_command(m, c, JOB_START, a.mode && !strcmp(a.mode, "fail") ? MODE_FAIL : MODE_REPLACE, &a, false);
                goto out;
        } else if (!strcmp(cmd, "stop")) {
                run_job_command(m, c, JOB_STOP, MODE_REPLACE, &a, false);
                goto out;
        } else if (!strcmp(cmd, "restart")) {
                run_job_command(m, c, JOB_RESTART, MODE_REPLACE, &a, false);
                goto out;
        } else if (!strcmp(cmd, "try-restart")) {
                run_job_command(m, c, JOB_TRY_RESTART, MODE_REPLACE, &a, false);
                goto out;
        } else if (!strcmp(cmd, "reload")) {
                run_job_command(m, c, JOB_RELOAD, MODE_REPLACE, &a, false);
                goto out;
        } else if (!strcmp(cmd, "reload-or-restart")) {
                run_job_command(m, c, JOB_RESTART, MODE_REPLACE, &a, true);
                goto out;
        } else if (!strcmp(cmd, "isolate") || !strcmp(cmd, "rescue") || !strcmp(cmd, "default")) {
                strv_t one = {0};
                if (!strcmp(cmd, "isolate")) {
                        if (a.pos.n != 1) {
                                reply(c, 1, "isolate needs exactly one target.\n");
                                goto out;
                        }
                        strv_pushd(&one, a.pos.v[0]);
                } else {
                        strv_pushd(&one, !strcmp(cmd, "rescue") ? "rescue.target" : "default.target");
                }
                strv_clear(&a.pos);
                a.pos = one;
                char *n = norm_name(a.pos.v[0]);
                free(a.pos.v[0]);
                a.pos.v[0] = n;
                run_job_command(m, c, JOB_START, MODE_ISOLATE, &a, false);
                goto out;
        } else if (!strcmp(cmd, "status")) {
                if (!a.pos.n) {
                        unsigned nfail = 0;
                        for (size_t i = 0; i < m->n_units; i++)
                                if (m->units[i]->active == ACTIVE_FAILED)
                                        nfail++;
                        char *up = fmt_span(now_ms() - m->t_start);
                        sb_printf(&o, "State: %s\n    Jobs: %u queued\n  Failed: %u units\n   Since: serviced up %s\n  Target: %s\n",
                                m->shutting_down ? "stopping" : (nfail ? "degraded" : (m->t_boot_done ? "running" : "starting")),
                                manager_n_jobs(m), nfail, up, m->startup_target ? m->startup_target->name : "-");
                        free(up);
                } else {
                        for (size_t i = 0; i < a.pos.n; i++) {
                                unit_t *u = get_unit(m, a.pos.v[i]);
                                if (i)
                                        sb_putc(&o, '\n');
                                describe_status(m, u, &o, a.color, a.lines >= 0 ? a.lines : 10);
                                int r = u->load == LOAD_NOT_FOUND ? 4 : (u->active == ACTIVE_ACTIVE || u->active == ACTIVE_RELOADING ? 0 : 3);
                                if (r > rc)
                                        rc = r;
                        }
                }
        } else if (!strcmp(cmd, "show")) {
                for (size_t i = 0; i < a.pos.n; i++) {
                        unit_t *u = get_unit(m, a.pos.v[i]);
                        if (i)
                                sb_putc(&o, '\n');
                        emit_show(m, u, &o, a.props);
                }
        } else if (!strcmp(cmd, "cat")) {
                for (size_t i = 0; i < a.pos.n; i++) {
                        unit_t *u = get_unit(m, a.pos.v[i]);
                        if (!u->fragment_path) {
                                sb_printf(&o, "No unit file for %s.\n", a.pos.v[i]);
                                rc = 1;
                                continue;
                        }
                        char *t = read_file(u->fragment_path, 64 * 1024, NULL);
                        sb_printf(&o, "# %s\n%s", u->fragment_path, t ? t : "");
                        free(t);
                        for (size_t d = 0; d < u->dropins.n; d++) {
                                t = read_file(u->dropins.v[d], 64 * 1024, NULL);
                                sb_printf(&o, "\n# %s\n%s", u->dropins.v[d], t ? t : "");
                                free(t);
                        }
                }
        } else if (!strcmp(cmd, "list-units")) {
                cmd_list_units(m, &a, &o);
        } else if (!strcmp(cmd, "list-unit-files")) {
                cmd_list_unit_files(m, &a, &o);
        } else if (!strcmp(cmd, "list-jobs")) {
                cmd_list_jobs(m, &o);
        } else if (!strcmp(cmd, "list-dependencies")) {
                unit_t *u = a.pos.n ? get_unit(m, a.pos.v[0]) : m->startup_target;
                if (!u || u->load != LOAD_LOADED) {
                        sb_puts(&o, "No such unit.\n");
                        rc = 1;
                } else {
                        strv_t seen = {0};
                        strv_pushd(&seen, u->name);
                        sb_printf(&o, "%s\n", u->name);
                        deptree(m, u, &o, "", a.reverse, a.all, 0, &seen, a.color);
                        strv_clear(&seen);
                }
        } else if (!strcmp(cmd, "is-active") || !strcmp(cmd, "is-failed") || !strcmp(cmd, "is-enabled")) {
                bool any = false;
                for (size_t i = 0; i < a.pos.n; i++) {
                        unit_t *u = get_unit(m, a.pos.v[i]);
                        const char *s;
                        bool ok;
                        if (!strcmp(cmd, "is-active")) {
                                s = active_state_name(u->active);
                                ok = u->active == ACTIVE_ACTIVE || u->active == ACTIVE_RELOADING;
                        } else if (!strcmp(cmd, "is-failed")) {
                                s = active_state_name(u->active);
                                ok = u->active == ACTIVE_FAILED;
                        } else {
                                s = u->load == LOAD_NOT_FOUND ? "not-found" : unit_file_state(m, u);
                                ok = !strncmp(s, "enabled", 7) || !strcmp(s, "static");
                        }
                        sb_printf(&o, "%s\n", s);
                        any |= ok;
                }
                rc = any ? 0 : (!strcmp(cmd, "is-enabled") ? 1 : 3);
        } else if (!strcmp(cmd, "enable") || !strcmp(cmd, "disable")) {
                bool en = cmd[0] == 'e', changed = false, now = false;
                for (size_t i = 0; i < a.pos.n; i++)
                        if (!strcmp(a.pos.v[i], "\1now"))
                                now = true;
                for (size_t i = 0; i < a.pos.n; i++) {
                        if (a.pos.v[i][0] == '\1')
                                continue;
                        unit_t *u = get_unit(m, a.pos.v[i]);
                        if (!u || u->load == LOAD_NOT_FOUND) {
                                sb_printf(&o, "Failed to %s unit: Unit file %s does not exist.\n", cmd, a.pos.v[i]);
                                rc = 1;
                                continue;
                        }
                        if ((en ? unit_enable(m, u, &o, &changed) : unit_disable(m, u, &o, &changed)) < 0)
                                rc = 1;
                }
                if (changed)
                        after_unit_files_changed(m);
                if (now && rc == 0) {
                        /* --now: start or stop what was just (dis)abled, without waiting */
                        for (size_t i = 0; i < a.pos.n; i++) {
                                if (a.pos.v[i][0] == '\1')
                                        continue;
                                unit_t *u = get_unit(m, a.pos.v[i]);
                                char *e = NULL;
                                bool noop;
                                manager_add_job(m, en ? JOB_START : JOB_STOP, u, MODE_REPLACE, &e, &noop);
                                if (e) {
                                        sb_printf(&o, "%s\n", e);
                                        free(e);
                                        rc = 1;
                                }
                        }
                }
        } else if (!strcmp(cmd, "mask") || !strcmp(cmd, "unmask")) {
                bool mk = cmd[0] == 'm';
                for (size_t i = 0; i < a.pos.n; i++) {
                        char *n = norm_name(a.pos.v[i]);
                        if (unit_mask(m, n, mk, &o) < 0)
                                rc = 1;
                        free(n);
                }
                after_unit_files_changed(m);
        } else if (!strcmp(cmd, "daemon-reload")) {
                after_unit_files_changed(m);
                log_msg(PD_NOTICE, "unit files reloaded");
        } else if (!strcmp(cmd, "reset-failed")) {
                if (!a.pos.n) {
                        for (size_t i = 0; i < m->n_units; i++)
                                if (m->units[i]->svc)
                                        svc_reset_failed(m, m->units[i]);
                } else {
                        for (size_t i = 0; i < a.pos.n; i++) {
                                unit_t *u = get_unit(m, a.pos.v[i]);
                                if (u->svc)
                                        svc_reset_failed(m, u);
                                else {
                                        sb_printf(&o, "Unit %s is not a service.\n", a.pos.v[i]);
                                        rc = 1;
                                }
                        }
                }
        } else if (!strcmp(cmd, "kill")) {
                for (size_t i = 0; i < a.pos.n; i++) {
                        unit_t *u = get_unit(m, a.pos.v[i]);
                        int r = u->svc ? svc_kill(m, u, a.sig, a.who) : -ESRCH;
                        if (r < 0) {
                                sb_printf(&o, "Failed to kill %s: no process to signal.\n", a.pos.v[i]);
                                rc = 1;
                        }
                }
        } else if (!strcmp(cmd, "get-default")) {
                char *p = xasprintf("%s/default.target", m->persist_dir);
                char buf[256];
                ssize_t n = readlink(p, buf, sizeof(buf) - 1);
                free(p);
                if (n > 0) {
                        buf[n] = 0;
                        sb_printf(&o, "%s\n", path_base(buf));
                } else {
                        sb_printf(&o, "%s\n", m->startup_target ? m->startup_target->name : "multi-user.target");
                }
        } else if (!strcmp(cmd, "set-default")) {
                unit_t *u = a.pos.n == 1 ? get_unit(m, a.pos.v[0]) : NULL;
                if (!u || u->type != UNIT_TARGET || u->load != LOAD_LOADED || !u->fragment_path) {
                        sb_puts(&o, "set-default needs one existing target.\n");
                        rc = 1;
                } else {
                        char *p = xasprintf("%s/default.target", m->persist_dir);
                        mkdir_p(m->persist_dir, 0755);
                        unlink(p);
                        if (symlink(u->fragment_path, p) < 0) {
                                sb_printf(&o, "Cannot create %s: %s\n", p, strerror(errno));
                                rc = 1;
                        } else {
                                sb_printf(&o, "Created symlink %s -> %s.\n", p, u->fragment_path);
                                after_unit_files_changed(m);
                        }
                        free(p);
                }
        } else if (!strcmp(cmd, "poweroff") || !strcmp(cmd, "reboot") || !strcmp(cmd, "halt") || !strcmp(cmd, "exit")) {
                shutdown_action_t act = cmd[0] == 'p' ? ACT_POWEROFF : cmd[0] == 'r' ? ACT_REBOOT : cmd[0] == 'h' ? ACT_HALT : ACT_EXIT;
                if (act == ACT_EXIT && m->is_pid1) {
                        reply(c, 1, "Refusing to exit as pid 1: use poweroff, reboot or halt.\n");
                        goto out;
                }
                reply(c, 0, "");
                manager_request_shutdown(m, act);
                goto out;
        } else if (!strcmp(cmd, "journal")) {
                cmd_journal(m, c, &a, &o);
                if (a.follow) {
                        sb_printf(&c->out, "RC 0 STREAM\n");
                        sb_putn(&c->out, o.s ? o.s : "", o.len);
                        c->executed = true;
                        goto out;
                }
        } else if (!strcmp(cmd, "analyze")) {
                cmd_analyze(m, &a, &o);
        } else {
                sb_printf(&o, "Unknown command '%s'.\n", cmd);
                rc = 2;
        }
        reply(c, rc, o.s ? o.s : "");
out:
        sb_free(&o);
        sb_free(&err);
        strv_clear(&a.pos);
}

static void process_line(manager_t *m, client_t *c)
{
        c->in[c->in_len] = 0;
        strv_t w = {0};
        if (split_words(c->in, &w) < 0 || w.n == 0) {
                reply(c, 2, "malformed request\n");
                strv_clear(&w);
                return;
        }
        c->executed = true;
        exec_command(m, c, &w);
        strv_clear(&w);
}

void ctl_client_io(manager_t *m, client_t *c, short revents)
{
        if (revents & POLLOUT) {
                while (c->out_off < c->out.len) {
                        ssize_t r = write(c->fd, c->out.s + c->out_off, c->out.len - c->out_off);
                        if (r < 0) {
                                if (errno == EINTR)
                                        continue;
                                if (errno == EAGAIN)
                                        break;
                                ctl_client_free(m, c);
                                return;
                        }
                        c->out_off += (size_t)r;
                }
                if (c->out_off >= c->out.len) {
                        if (c->close_after && c->pending == 0) {
                                ctl_client_free(m, c);
                                return;
                        }
                        /* trim what was sent so a follower does not grow forever */
                        sb_free(&c->out);
                        c->out_off = 0;
                }
        }
        if (revents & POLLIN) {
                if (c->executed && !c->follow) {
                        char tmp[64];
                        ssize_t r = read(c->fd, tmp, sizeof(tmp));
                        if (r == 0 || (r < 0 && errno != EAGAIN && errno != EINTR)) {
                                ctl_client_free(m, c);
                                return;
                        }
                } else if (c->executed && c->follow) {
                        char tmp[64];
                        ssize_t r = read(c->fd, tmp, sizeof(tmp));
                        if (r == 0 || (r < 0 && errno != EAGAIN && errno != EINTR)) {
                                ctl_client_free(m, c);       /* the follower hung up */
                                return;
                        }
                } else {
                        ssize_t r = read(c->fd, c->in + c->in_len, CTL_LINE_MAX - 1 - c->in_len);
                        if (r == 0 || (r < 0 && errno != EAGAIN && errno != EINTR)) {
                                ctl_client_free(m, c);
                                return;
                        }
                        if (r > 0) {
                                c->in_len += (size_t)r;
                                char *nl = memchr(c->in, '\n', c->in_len);
                                if (nl) {
                                        *nl = 0;
                                        c->in_len = (size_t)(nl - c->in);
                                        process_line(m, c);
                                } else if (c->in_len >= CTL_LINE_MAX - 1) {
                                        reply(c, 2, "request too long\n");
                                }
                        }
                }
        }
        if (revents & (POLLHUP | POLLERR)) {
                if (!(revents & POLLIN)) {
                        ctl_client_free(m, c);
                        return;
                }
        }
}
