/* SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * manager.c -- the manager: transactions, jobs, the event loop, shutdown.
 *
 * Asking for a unit builds a *transaction*: the closure of the request over
 * Requires / Wants / BindsTo / Conflicts / PartOf, with one job per unit.
 * Jobs of the same unit are merged, the ones that cannot be (a start and a
 * stop) are arbitrated -- the user's request wins, then the ones that only
 * came through Wants=.  After= / Before= edges between the jobs must be
 * acyclic; a cycle is broken by dropping a weak job, or the whole
 * transaction is refused.  What survives is installed on the units, and
 * manager_run_queue() runs a job once everything that must be ordered
 * before it has finished.
 */
#include "serviced.h"

#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

manager_t *the_manager;

/* ------------------------------------------------------------ messages */

void con_write(manager_t *m, const char *s)
{
        (void)m;
        size_t n = strlen(s);
        while (n) {
                ssize_t r = write(1, s, n);
                if (r < 0) {
                        if (errno == EINTR)
                                continue;
                        return;
                }
                s += r;
                n -= (size_t)r;
        }
}

void log_msg(int prio, const char *fmt, ...)
{
        va_list ap;
        va_start(ap, fmt);
        char *msg = xvasprintf(fmt, ap);
        va_end(ap);
        manager_t *m = the_manager;
        if (m)
                journal_add(m, "serviced", prio, "serviced", msg, false);
        if (!m || m->debug || prio <= PD_WARN || (prio <= PD_NOTICE && m->is_pid1)) {
                const char *c0 = "", *c1 = "";
                if (!m || m->console_log) {
                        c1 = C_RESET;
                        c0 = prio <= PD_ERR ? C_LRED : prio == PD_WARN ? C_LYELLOW : "";
                }
                char *line = xasprintf("%sserviced: %s%s\n", c0, msg, c1);
                size_t n = strlen(line);
                ssize_t r = write(2, line, n);
                (void)r;
                free(line);
        }
        free(msg);
}

void con_status(manager_t *m, const char *tag, const char *color, const char *fmt, ...)
{
        if (!m->show_status)
                return;
        va_list ap;
        va_start(ap, fmt);
        char *msg = xvasprintf(fmt, ap);
        va_end(ap);
        char *line;
        if (m->console_log)
                line = xasprintf("[ %s%s%s ] %s\n", color, tag, C_RESET, msg);
        else
                line = xasprintf("[ %s ] %s\n", tag, msg);
        con_write(m, line);
        free(line);
        free(msg);
}

/* ------------------------------------------------------------- job names */

const char *job_type_name(job_type_t t)
{
        static const char *const n[] = {"start", "stop", "reload", "restart", "try-restart", "verify-active", "nop"};
        return n[t];
}

const char *job_result_name(job_result_t r)
{
        static const char *const n[] = {"done", "canceled", "timeout", "failed", "dependency", "skipped", "invalid"};
        return n[r];
}

static bool job_is_up(job_type_t t)
{
        return t != JOB_STOP;
}

static bool is_down(active_state_t s)
{
        return s == ACTIVE_INACTIVE || s == ACTIVE_FAILED;
}

static bool ulist_has(const ulist_t *l, const unit_t *u)
{
        for (size_t i = 0; i < l->n; i++)
                if (l->v[i] == u)
                        return true;
        return false;
}

unsigned manager_n_jobs(manager_t *m)
{
        unsigned n = 0;
        for (size_t i = 0; i < m->n_units; i++)
                if (m->units[i]->job)
                        n++;
        return n;
}

void job_add_waiter(job_t *j, client_t *c)
{
        waiter_t *w = xcalloc(1, sizeof(*w));
        w->client = c;
        w->next = j->waiters;
        j->waiters = w;
}

void job_drop_client(manager_t *m, client_t *c)
{
        for (size_t i = 0; i < m->n_units; i++) {
                job_t *j = m->units[i]->job;
                if (!j)
                        continue;
                for (waiter_t **pp = &j->waiters; *pp;) {
                        if ((*pp)->client == c) {
                                waiter_t *w = *pp;
                                *pp = w->next;
                                free(w);
                        } else {
                                pp = &(*pp)->next;
                        }
                }
        }
}

/* ------------------------------------------------------------ finishing */

static void job_finish(manager_t *m, job_t *j, job_result_t r);

static void print_job_result(manager_t *m, job_t *j, job_result_t r)
{
        unit_t *u = j->unit;
        const char *d = u->description ? u->description : u->name;
        bool target = u->type == UNIT_TARGET;
        if (r == JR_SKIPPED || r == JR_CANCELED)
                return;
        switch (j->type) {
        case JOB_START:
        case JOB_RESTART:
                if (r == JR_DONE)
                        con_status(m, "  OK  ", C_LGREEN, target ? "Reached target %s." : "Started %s.", d);
                else if (r == JR_DEPENDENCY)
                        con_status(m, "DEPEND", C_LRED, "Dependency failed for %s.", d);
                else
                        con_status(m, "FAILED", C_LRED, "Failed to start %s.", d);
                break;
        case JOB_STOP:
                if (r == JR_DONE)
                        con_status(m, "  OK  ", C_LGREEN, target ? "Stopped target %s." : "Stopped %s.", d);
                else
                        con_status(m, "FAILED", C_LRED, "Failed to stop %s.", d);
                break;
        case JOB_RELOAD:
                if (r == JR_DONE)
                        con_status(m, "  OK  ", C_LGREEN, "Reloaded %s.", d);
                else
                        con_status(m, "FAILED", C_LRED, "Failed to reload %s.", d);
                break;
        default:
                break;
        }
}

static void job_finish(manager_t *m, job_t *j, job_result_t r)
{
        unit_t *u = j->unit;
        if (u->job == j)
                u->job = NULL;
        log_msg(PD_DEBUG, "job %u %s/%s finished: %s", j->id, u->name, job_type_name(j->type), job_result_name(r));
        print_job_result(m, j, r);

        for (waiter_t *w = j->waiters, *next; w; w = next) {
                next = w->next;
                ctl_job_finished(m, w->client, j, r);
                free(w);
        }
        j->waiters = NULL;

        if (u == m->startup_target && !m->t_boot_done && (j->type == JOB_START)) {
                m->t_boot_done = now_ms();
                char *span = fmt_span(m->t_boot_done - m->t_start);
                if (r == JR_DONE)
                        con_status(m, "  OK  ", C_LGREEN, "Startup finished in %s.", span);
                log_msg(PD_NOTICE, "startup %s in %s", r == JR_DONE ? "finished" : "ended with errors", span);
                free(span);
        }

        bool bad = r == JR_FAILED || r == JR_TIMEOUT || r == JR_DEPENDENCY || r == JR_INVALID;
        if (bad && job_is_up(j->type) && j->type != JOB_RELOAD) {
                static const dep_t rev[] = {D_REQUIRED_BY, D_BOUND_BY, D_REQUISITE_OF};
                for (size_t k = 0; k < 3; k++) {
                        ulist_t *l = &u->deps[rev[k]];
                        for (size_t i = 0; i < l->n; i++) {
                                unit_t *x = l->v[i];
                                if (x->job && x->job != j && (x->job->type == JOB_START || x->job->type == JOB_RESTART ||
                                    x->job->type == JOB_TRY_RESTART || x->job->type == JOB_VERIFY_ACTIVE))
                                        job_finish(m, x->job, JR_DEPENDENCY);
                        }
                }
        }
        free(j);
        m->queue_dirty = true;
}

/* ------------------------------------------------------------ job running */

static void restart_phase_start(manager_t *m, job_t *j);

static bool job_runnable(manager_t *m, job_t *j)
{
        (void)m;
        unit_t *u = j->unit;
        const ulist_t *l = job_is_up(j->type) ? &u->deps[D_AFTER] : &u->deps[D_BEFORE];
        for (size_t i = 0; i < l->n; i++)
                if (l->v[i]->job && l->v[i]->job != j)
                        return false;
        if ((j->type == JOB_START || (j->type == JOB_RESTART && j->phase == 1)) && u->active == ACTIVE_DEACTIVATING)
                return false;
        return true;
}

static void start_part(manager_t *m, job_t *j)
{
        unit_t *u = j->unit;
        unsigned id = j->id;
        if (u->active == ACTIVE_ACTIVE || u->active == ACTIVE_RELOADING) {
                job_finish(m, j, JR_DONE);
                return;
        }
        char *why;
        bool is_assert;
        if (!unit_conditions_ok(m, u, &why, &is_assert)) {
                log_msg(PD_INFO, "%s: %s", u->name, why);
                job_result_t r = is_assert ? JR_FAILED : JR_SKIPPED;
                free(why);
                job_finish(m, j, r);
                return;
        }
        if (u->type == UNIT_TARGET) {
                unit_set_active(m, u, ACTIVE_ACTIVE);
                return;
        }
        int rc = svc_start(m, u);
        if (u->job && u->job->id == id && rc < 0 && rc != -EAGAIN) {
                log_msg(PD_ERR, "%s: cannot start: %s", u->name, strerror(-rc));
                job_finish(m, u->job, JR_FAILED);
        }
}

static void job_run(manager_t *m, job_t *j)
{
        unit_t *u = j->unit;
        unsigned id = j->id;
        j->running = true;

        if (j->type == JOB_TRY_RESTART)
                j->type = is_down(u->active) ? JOB_NOP : JOB_RESTART;

        switch (j->type) {
        case JOB_NOP:
                job_finish(m, j, JR_DONE);
                break;
        case JOB_VERIFY_ACTIVE:
                job_finish(m, j, u->active == ACTIVE_ACTIVE ? JR_DONE : JR_DEPENDENCY);
                break;
        case JOB_START:
                if (u->load != LOAD_LOADED) {
                        job_finish(m, j, JR_INVALID);
                        break;
                }
                start_part(m, j);
                break;
        case JOB_STOP:
                if (is_down(u->active)) {
                        job_finish(m, j, JR_DONE);
                } else if (u->type == UNIT_TARGET) {
                        unit_set_active(m, u, ACTIVE_INACTIVE);
                } else {
                        svc_stop(m, u);
                }
                break;
        case JOB_RELOAD:
                if (u->type == UNIT_TARGET || u->active == ACTIVE_ACTIVE) {
                        if (u->type == UNIT_TARGET) {
                                job_finish(m, j, JR_DONE);
                        } else {
                                int rc = svc_reload(m, u);
                                if (u->job && u->job->id == id) {
                                        if (rc == -EOPNOTSUPP || rc == -ENOEXEC)
                                                job_finish(m, u->job, JR_FAILED);
                                        else if (rc == 0 && u->active == ACTIVE_ACTIVE)
                                                job_finish(m, u->job, JR_DONE);
                                }
                        }
                } else {
                        job_finish(m, j, JR_FAILED);
                }
                break;
        case JOB_RESTART:
                j->phase = 0;
                if (is_down(u->active)) {
                        restart_phase_start(m, j);
                } else if (u->type == UNIT_TARGET) {
                        unit_set_active(m, u, ACTIVE_INACTIVE);
                } else {
                        svc_stop(m, u);
                }
                break;
        default:
                job_finish(m, j, JR_DONE);
                break;
        }
}

static void restart_phase_start(manager_t *m, job_t *j)
{
        j->phase = 1;
        if (!job_runnable(m, j))
                return;       /* the start half runs once the unit settled */
        start_part(m, j);
}

/* The unit moved: see whether its job is finished or can go on. */
static void job_progress(manager_t *m, job_t *j, active_state_t old, active_state_t now)
{
        unit_t *u = j->unit;
        if (!j->running)
                return;
        switch (j->type) {
        case JOB_STOP:
                if (is_down(now))
                        job_finish(m, j, JR_DONE);
                break;
        case JOB_RELOAD:
                if (now == ACTIVE_ACTIVE && old == ACTIVE_RELOADING)
                        job_finish(m, j, u->svc && u->svc->rt.reload_failed ? JR_FAILED : JR_DONE);
                break;
        case JOB_RESTART:
                if (j->phase == 0) {
                        if (is_down(now))
                                restart_phase_start(m, j);
                        break;
                }
                __attribute__((fallthrough));
                /* the start half is the plain START logic below */
        case JOB_START:
                if (now == ACTIVE_ACTIVE || now == ACTIVE_RELOADING) {
                        job_finish(m, j, JR_DONE);
                } else if (is_down(now)) {
                        bool oneshot_ok = u->svc && now == ACTIVE_INACTIVE && u->svc->rt.result == RES_SUCCESS;
                        job_finish(m, j, oneshot_ok ? JR_DONE : JR_FAILED);
                }
                break;
        default:
                break;
        }
}

void unit_set_active(manager_t *m, unit_t *u, active_state_t s)
{
        active_state_t old = u->active;
        if (old == s)
                return;
        u->active = s;
        unit_notify(m, u, old, s);
}

void unit_notify(manager_t *m, unit_t *u, active_state_t old, active_state_t now)
{
        uint64_t t = now_ms();
        if (is_down(old) && !is_down(now))
                u->t_inactive_exit = t;
        if (now == ACTIVE_ACTIVE && old != ACTIVE_RELOADING)
                u->t_active_enter = t;
        if (!is_down(old) && is_down(now))
                u->t_inactive_enter = t;
        if (old == ACTIVE_ACTIVE && now != ACTIVE_RELOADING)
                u->t_active_exit = t;

        if (u->job)
                job_progress(m, u->job, old, now);

        bool went_down = is_down(now) && !is_down(old);
        if (went_down && !m->shutting_down) {
                /* BindsTo=: a bound unit dies with the unit it is bound to */
                ulist_t *l = &u->deps[D_BOUND_BY];
                for (size_t i = 0; i < l->n; i++) {
                        unit_t *x = l->v[i];
                        if (!is_down(x->active) && !(x->job && x->job->type == JOB_STOP)) {
                                char *err = NULL;
                                bool noop;
                                log_msg(PD_INFO, "%s: stopping, it is bound to %s", x->name, u->name);
                                manager_add_job(m, JOB_STOP, x, MODE_REPLACE, &err, &noop);
                                free(err);
                        }
                }
        }
        if (now == ACTIVE_FAILED && old != ACTIVE_FAILED && !m->shutting_down) {
                ulist_t *l = &u->deps[D_ON_FAILURE];
                for (size_t i = 0; i < l->n; i++) {
                        char *err = NULL;
                        bool noop;
                        log_msg(PD_NOTICE, "%s failed, starting %s", u->name, l->v[i]->name);
                        manager_add_job(m, JOB_START, l->v[i], MODE_REPLACE, &err, &noop);
                        free(err);
                }
        }
        if (now == ACTIVE_FAILED && old != ACTIVE_FAILED && u->type == UNIT_SERVICE && !u->job) {
                const char *res = svc_result_name(u->svc->rt.result);
                con_status(m, "FAILED", C_LRED, "%s failed (%s).", u->description ? u->description : u->name, res);
        }
        m->queue_dirty = true;
}

void manager_run_queue(manager_t *m)
{
        for (int guard = 0; guard < 1000; guard++) {
                typedef struct { unit_t *u; unsigned id; } ref_t;
                ref_t *refs = NULL;
                size_t n = 0;
                for (size_t i = 0; i < m->n_units; i++) {
                        job_t *j = m->units[i]->job;
                        if (j && !j->running) {
                                refs = xrealloc(refs, (n + 1) * sizeof(ref_t));
                                refs[n].u = m->units[i];
                                refs[n].id = j->id;
                                n++;
                        }
                }
                /* oldest job first: stable, deterministic start order */
                for (size_t a = 1; a < n; a++) {
                        ref_t x = refs[a];
                        size_t b = a;
                        while (b > 0 && refs[b - 1].id > x.id) {
                                refs[b] = refs[b - 1];
                                b--;
                        }
                        refs[b] = x;
                }
                bool progressed = false;
                for (size_t i = 0; i < n; i++) {
                        job_t *j = refs[i].u->job;
                        if (!j || j->id != refs[i].id || j->running)
                                continue;
                        if (!job_runnable(m, j))
                                continue;
                        job_run(m, j);
                        progressed = true;
                }
                free(refs);
                if (progressed)
                        continue;

                /* Deadlock guard: waiting jobs, nothing running, nothing runnable. */
                bool any_running = false, any_waiting = false;
                job_t *oldest = NULL;
                for (size_t i = 0; i < m->n_units; i++) {
                        job_t *j = m->units[i]->job;
                        if (!j)
                                continue;
                        if (j->running)
                                any_running = true;
                        else {
                                any_waiting = true;
                                if (!oldest || j->id < oldest->id)
                                        oldest = j;
                        }
                }
                if (any_waiting && !any_running && oldest) {
                        log_msg(PD_WARN, "ordering deadlock: forcing %s/%s", oldest->unit->name, job_type_name(oldest->type));
                        job_run(m, oldest);
                        continue;
                }
                return;
        }
}

/* ----------------------------------------------------------- transactions */

typedef struct {
        unit_t *u;
        job_type_t type;
        bool anchor, weak, drop;
} tj_t;

typedef struct {
        tj_t *v;
        size_t n, cap;
        char *err;
        bool no_expand;
} trans_t;

static void t_error(trans_t *t, const char *fmt, ...) __attribute__((format(printf, 2, 3)));

static void t_error(trans_t *t, const char *fmt, ...)
{
        if (t->err)
                return;
        va_list ap;
        va_start(ap, fmt);
        t->err = xvasprintf(fmt, ap);
        va_end(ap);
}

static int rank_of(job_type_t t)
{
        switch (t) {
        case JOB_NOP: return 0;
        case JOB_VERIFY_ACTIVE: return 1;
        case JOB_TRY_RESTART: return 2;
        case JOB_RELOAD: return 3;
        case JOB_START: return 4;
        case JOB_RESTART: return 5;
        default: return -1;
        }
}

static bool merge_types(job_type_t a, job_type_t b, job_type_t *out)
{
        if (a == JOB_STOP && b == JOB_STOP) { *out = JOB_STOP; return true; }
        if (a == JOB_STOP || b == JOB_STOP) {
                job_type_t o = a == JOB_STOP ? b : a;
                if (o == JOB_TRY_RESTART || o == JOB_NOP) { *out = JOB_STOP; return true; }
                return false;
        }
        *out = rank_of(a) >= rank_of(b) ? a : b;
        if ((a == JOB_RELOAD && b == JOB_START) || (a == JOB_START && b == JOB_RELOAD))
                *out = JOB_RESTART;
        return true;
}

static bool active_ish(const unit_t *u)
{
        return !is_down(u->active) || u->job;
}

static int t_add(manager_t *m, trans_t *t, unit_t *u, job_type_t type, bool anchor, bool weak, int depth);

static int t_expand(manager_t *m, trans_t *t, size_t idx, int depth)
{
        unit_t *u = t->v[idx].u;
        job_type_t type = t->v[idx].type;
        bool weak = t->v[idx].weak;
        if (t->no_expand)
                return 0;

        if (type == JOB_START || type == JOB_RESTART) {
                static const dep_t strong[] = {D_REQUIRES, D_BINDS_TO};
                for (size_t k = 0; k < 2; k++) {
                        ulist_t *l = &u->deps[strong[k]];
                        for (size_t i = 0; i < l->n; i++) {
                                int r = t_add(m, t, l->v[i], JOB_START, false, weak, depth + 1);
                                if (r < 0 && !weak)
                                        return r;
                                if (r < 0) { free(t->err); t->err = NULL; }
                        }
                }
                ulist_t *l = &u->deps[D_REQUISITE];
                for (size_t i = 0; i < l->n; i++) {
                        if (l->v[i]->active != ACTIVE_ACTIVE && !weak) {
                                t_error(t, "Unit %s is required by %s but is not active.", l->v[i]->name, u->name);
                                return -ENOEXEC;
                        }
                }
                l = &u->deps[D_WANTS];
                for (size_t i = 0; i < l->n; i++) {
                        if (t_add(m, t, l->v[i], JOB_START, false, true, depth + 1) < 0) {
                                log_msg(PD_DEBUG, "%s: ignoring Wants=%s: %s", u->name, l->v[i]->name, t->err ? t->err : "?");
                                free(t->err);
                                t->err = NULL;
                        }
                }
                static const dep_t conf[] = {D_CONFLICTS, D_CONFLICTED_BY};
                for (size_t k = 0; k < 2; k++) {
                        l = &u->deps[conf[k]];
                        for (size_t i = 0; i < l->n; i++) {
                                if (!active_ish(l->v[i]))
                                        continue;
                                int r = t_add(m, t, l->v[i], JOB_STOP, false, weak, depth + 1);
                                if (r < 0 && !weak)
                                        return r;
                                if (r < 0) { free(t->err); t->err = NULL; }
                        }
                }
        }
        if (type == JOB_STOP || type == JOB_RESTART) {
                static const dep_t rev[] = {D_REQUIRED_BY, D_BOUND_BY, D_CONSISTS_OF};
                for (size_t k = 0; k < 3; k++) {
                        ulist_t *l = &u->deps[rev[k]];
                        for (size_t i = 0; i < l->n; i++) {
                                if (!active_ish(l->v[i]))
                                        continue;
                                int r = t_add(m, t, l->v[i], type == JOB_STOP ? JOB_STOP : JOB_TRY_RESTART, false, weak, depth + 1);
                                if (r < 0 && !weak)
                                        return r;
                                if (r < 0) { free(t->err); t->err = NULL; }
                        }
                }
        }
        return 0;
}

static int t_add(manager_t *m, trans_t *t, unit_t *u, job_type_t type, bool anchor, bool weak, int depth)
{
        if (depth > 64) {
                t_error(t, "Dependency chain too deep at %s.", u->name);
                return -ELOOP;
        }
        if (u->load != LOAD_LOADED) {
                if (!job_is_up(type) || type == JOB_TRY_RESTART) {
                        if (anchor) {
                                t_error(t, "Unit %s not loaded.", u->name);
                                return -ENOENT;
                        }
                        return 0;
                }
                if (u->load == LOAD_MASKED)
                        t_error(t, "Unit %s is masked.", u->name);
                else if (u->load == LOAD_NOT_FOUND)
                        t_error(t, "Unit %s not found.", u->name);
                else
                        t_error(t, "Unit %s failed to load: %s.", u->name, u->load_error ? u->load_error : "unknown error");
                return -ENOENT;
        }
        size_t idx = t->n;
        for (size_t i = 0; i < t->n; i++)
                if (t->v[i].u == u && !t->v[i].drop) {
                        idx = i;
                        break;
                }
        bool changed;
        if (idx == t->n) {
                if (t->n == t->cap) {
                        t->cap = t->cap ? t->cap * 2 : 16;
                        t->v = xrealloc(t->v, t->cap * sizeof(tj_t));
                }
                t->v[t->n++] = (tj_t){u, type, anchor, weak, false};
                changed = true;
        } else {
                tj_t *e = &t->v[idx];
                job_type_t merged;
                if (merge_types(e->type, type, &merged)) {
                        changed = merged != e->type || (!weak && e->weak) || (anchor && !e->anchor);
                        e->type = merged;
                        if (!weak)
                                e->weak = false;
                        e->anchor |= anchor;
                } else if (anchor && !e->anchor) {
                        e->type = type; e->anchor = true; e->weak = false;
                        changed = true;
                } else if (e->anchor && !anchor) {
                        if (weak)
                                return 0;
                        t_error(t, "Transaction contains conflicting jobs '%s' and '%s' for %s.", job_type_name(e->type), job_type_name(type), u->name);
                        return -EDEADLK;
                } else if (weak) {
                        return 0;
                } else if (e->weak) {
                        e->type = type; e->weak = false;
                        changed = true;
                } else {
                        t_error(t, "Transaction contains conflicting jobs '%s' and '%s' for %s.", job_type_name(e->type), job_type_name(type), u->name);
                        return -EDEADLK;
                }
        }
        if (!changed)
                return 0;
        return t_expand(m, t, idx, depth);
}

/* Does job a (of the transaction) have to wait for job b? */
static bool t_waits(const tj_t *a, const tj_t *b)
{
        if (a->u == b->u)
                return false;
        return job_is_up(a->type) ? ulist_has(&a->u->deps[D_AFTER], b->u) : ulist_has(&a->u->deps[D_BEFORE], b->u);
}

static void t_prune(trans_t *t)
{
        for (size_t i = 0; i < t->n; i++) {
                tj_t *e = &t->v[i];
                unit_t *u = e->u;
                switch (e->type) {
                case JOB_START: e->drop = u->active == ACTIVE_ACTIVE && !u->job; break;
                case JOB_STOP:
                case JOB_TRY_RESTART: e->drop = is_down(u->active) && !u->job; break;
                case JOB_VERIFY_ACTIVE: e->drop = u->active == ACTIVE_ACTIVE; break;
                case JOB_NOP: e->drop = true; break;
                default: break;
                }
        }
}

/* Returns true when a cycle was found and broken (or an error set). */
static bool t_break_cycle(trans_t *t)
{
        size_t n = t->n;
        int *color = xcalloc(n, sizeof(int));
        size_t *stack = xmalloc(n * sizeof(size_t) * 2 + sizeof(size_t));
        size_t *iter = xcalloc(n, sizeof(size_t));
        bool found = false;
        for (size_t root = 0; root < n && !found; root++) {
                if (color[root] || t->v[root].drop)
                        continue;
                size_t sp = 0;
                stack[sp++] = root;
                color[root] = 1;
                while (sp && !found) {
                        size_t cur = stack[sp - 1];
                        if (iter[cur] >= n) {
                                color[cur] = 2;
                                sp--;
                                continue;
                        }
                        size_t nxt = iter[cur]++;
                        if (t->v[nxt].drop || !t_waits(&t->v[cur], &t->v[nxt]))
                                continue;
                        if (color[nxt] == 0) {
                                color[nxt] = 1;
                                stack[sp++] = nxt;
                        } else if (color[nxt] == 1) {
                                /* cycle: stack from nxt to the top */
                                size_t from = 0;
                                while (stack[from] != nxt)
                                        from++;
                                size_t victim = n;
                                for (size_t k = from; k < sp; k++) {
                                        tj_t *c = &t->v[stack[k]];
                                        if (!c->anchor && c->weak) {
                                                victim = stack[k];
                                                break;
                                        }
                                }
                                if (victim == n) {
                                        sb_t path;
                                        sb_init(&path);
                                        for (size_t k = from; k < sp; k++)
                                                sb_printf(&path, "%s%s", k > from ? " -> " : "", t->v[stack[k]].u->name);
                                        t_error(t, "Transaction order is cyclic: %s -> %s.", path.s ? path.s : "", t->v[nxt].u->name);
                                        sb_free(&path);
                                } else {
                                        log_msg(PD_WARN, "ordering cycle: dropping %s/%s from the transaction",
                                                t->v[victim].u->name, job_type_name(t->v[victim].type));
                                        t->v[victim].drop = true;
                                }
                                found = true;
                        }
                }
        }
        free(color);
        free(stack);
        free(iter);
        return found;
}

job_t *manager_add_job(manager_t *m, job_type_t type, unit_t *u, job_mode_t mode, char **err, bool *noop)
{
        *noop = false;
        *err = NULL;
        if (m->shutting_down && type != JOB_STOP) {
                *err = xstrdup("Transaction refused: the system is shutting down.");
                return NULL;
        }
        if (type == JOB_START || type == JOB_RESTART || type == JOB_RELOAD || type == JOB_TRY_RESTART) {
                /* targets cannot be reloaded, units must exist */
        }
        trans_t t = {0};
        t.no_expand = mode == MODE_IGNORE_DEPS;
        int r = t_add(m, &t, u, type, true, false, 0);
        if (r == 0 && mode == MODE_ISOLATE) {
                if (u->type != UNIT_TARGET || !u->allow_isolate) {
                        t_error(&t, "Unit %s may not be isolated (AllowIsolate= is not set).", u->name);
                        r = -EINVAL;
                } else {
                        for (size_t i = 0; i < m->n_units && r == 0; i++) {
                                unit_t *x = m->units[i];
                                if (x == u || x->load != LOAD_LOADED || x->ignore_on_isolate || is_down(x->active))
                                        continue;
                                bool in = false;
                                for (size_t k = 0; k < t.n; k++)
                                        if (t.v[k].u == x && job_is_up(t.v[k].type))
                                                in = true;
                                if (!in)
                                        t_add(m, &t, x, JOB_STOP, false, true, 1);
                        }
                }
        }
        if (r == 0) {
                t_prune(&t);
                while (t_break_cycle(&t) && !t.err)
                        ;
        }
        if (r == 0 && t.err)
                r = -ELOOP;
        if (r == 0 && mode == MODE_FAIL) {
                for (size_t i = 0; i < t.n; i++)
                        if (!t.v[i].drop && t.v[i].u->job && t.v[i].u->job->type != t.v[i].type) {
                                t_error(&t, "Transaction is destructive: %s has a queued %s job.", t.v[i].u->name,
                                        job_type_name(t.v[i].u->job->type));
                                r = -EBUSY;
                                break;
                        }
        }
        if (r < 0) {
                *err = t.err ? t.err : xasprintf("Failed to enqueue job for %s.", u->name);
                t.err = NULL;
                free(t.v);
                return NULL;
        }

        job_t *anchor = NULL;
        bool installed_any = false;
        for (size_t i = 0; i < t.n; i++) {
                tj_t *e = &t.v[i];
                if (e->drop)
                        continue;
                unit_t *x = e->u;
                job_t *old = x->job;
                if (old && old->type == e->type && e->type != JOB_RESTART) {
                        if (e->anchor && x == u)
                                anchor = old;
                        continue;
                }
                if (old)
                        job_finish(m, old, JR_CANCELED);
                job_t *j = xcalloc(1, sizeof(*j));
                j->id = ++m->next_job_id;
                j->unit = x;
                j->type = e->type;
                j->matters = !e->weak;
                j->t_enqueue = now_ms();
                x->job = j;
                installed_any = true;
                if (x == u)
                        anchor = j;
        }
        free(t.v);
        if (!anchor)
                *noop = !installed_any;
        m->queue_dirty = true;
        return anchor;
}

/* -------------------------------------------------------------- shutdown */

void manager_wake(manager_t *m)
{
        m->queue_dirty = true;
}

void manager_request_shutdown(manager_t *m, shutdown_action_t a)
{
        if (m->shutting_down)
                return;
        m->action = a;
        m->shutting_down = true;
        m->shutdown_deadline = now_ms() + m->shutdown_timeout_ms;
        /* An interactive shell ignores SIGTERM; give services a short grace
         * to stop cleanly, then force the rest down so a shutdown never
         * waits for the user to type exit. */
        m->shutdown_kill_at = now_ms() + 1000;
        log_msg(PD_NOTICE, "shutting down (%s)", a == ACT_REBOOT ? "reboot" : a == ACT_POWEROFF ? "power off" : a == ACT_HALT ? "halt" : "exit");
        con_status(m, "  OK  ", C_LGREEN, "Stopping all services...");

        trans_t t = {0};
        for (size_t i = 0; i < m->n_units; i++) {
                unit_t *x = m->units[i];
                if (x->load == LOAD_LOADED && active_ish(x))
                        t_add(m, &t, x, JOB_STOP, true, false, 1);
        }
        free(t.err);
        for (size_t i = 0; i < t.n; i++) {
                unit_t *x = t.v[i].u;
                if (x->job)
                        job_finish(m, x->job, JR_CANCELED);
                job_t *j = xcalloc(1, sizeof(*j));
                j->id = ++m->next_job_id;
                j->unit = x;
                j->type = JOB_STOP;
                j->matters = true;
                j->t_enqueue = now_ms();
                x->job = j;
        }
        free(t.v);
        m->queue_dirty = true;
}

static void reap_all(manager_t *m);

static void shutdown_finalize(manager_t *m)
{
        log_msg(PD_NOTICE, "all units stopped");
        if (!m->is_pid1) {
                m->quit = true;
                return;
        }
        con_write(m, "Sending SIGTERM to remaining processes...\n");
        kill(-1, SIGTERM);
        for (int i = 0; i < 15; i++) {
                poll(NULL, 0, 100);
                reap_all(m);
        }
        con_write(m, "Sending SIGKILL to remaining processes...\n");
        kill(-1, SIGKILL);
        poll(NULL, 0, 200);
        reap_all(m);
        sync();
        con_write(m, m->action == ACT_REBOOT ? "Rebooting.\n" : m->action == ACT_HALT ? "System halted.\n" : "Powering off.\n");
        int cmd = m->action == ACT_REBOOT ? RB_AUTOBOOT : m->action == ACT_HALT ? RB_HALT_SYSTEM : RB_POWER_OFF;
        reboot(cmd);
        m->quit = true;        /* reboot() returned: leave, the kernel falls back to its shell */
}

static void shutdown_check(manager_t *m)
{
        if (!m->shutting_down)
                return;
        uint64_t now = now_ms();
        if (manager_n_jobs(m) == 0) {
                shutdown_finalize(m);
                return;
        }
        if (m->shutdown_kill_at && now >= m->shutdown_kill_at) {
                m->shutdown_kill_at = 0;
                log_msg(PD_WARN, "shutdown grace expired with %u jobs left, killing", manager_n_jobs(m));
                for (size_t i = 0; i < m->n_units; i++) {
                        unit_t *u = m->units[i];
                        if (u->svc && u->svc->rt.pgid > 1)
                                kill(-u->svc->rt.pgid, SIGKILL);
                        if (u->svc && u->svc->rt.main_pid > 1)
                                kill(u->svc->rt.main_pid, SIGKILL);
                        if (u->job)
                                job_finish(m, u->job, JR_DONE);
                }
                shutdown_finalize(m);
                return;
        }
        if (now >= m->shutdown_deadline) {
                log_msg(PD_ERR, "shutdown timed out with %u jobs left, killing", manager_n_jobs(m));
                for (size_t i = 0; i < m->n_units; i++) {
                        unit_t *u = m->units[i];
                        if (u->svc && u->svc->rt.pgid > 1)
                                kill(-u->svc->rt.pgid, SIGKILL);
                        if (u->svc && u->svc->rt.main_pid > 1)
                                kill(u->svc->rt.main_pid, SIGKILL);
                        if (u->job)
                                job_finish(m, u->job, JR_TIMEOUT);
                }
                shutdown_finalize(m);
        }
}

/* ------------------------------------------------------------------ config */

static void apply_conf(manager_t *m, const char *key, const char *val)
{
        uint64_t v;
        bool b;
        if (!strcmp(key, "DefaultTimeoutStartSec") && parse_span_ms(val, &v) == 0) m->def_timeout_start = v;
        else if (!strcmp(key, "DefaultTimeoutStopSec") && parse_span_ms(val, &v) == 0) m->def_timeout_stop = v;
        else if (!strcmp(key, "DefaultRestartSec") && parse_span_ms(val, &v) == 0) m->def_restart_ms = v;
        else if (!strcmp(key, "DefaultStartLimitIntervalSec") && parse_span_ms(val, &v) == 0) m->def_sl_interval = v;
        else if (!strcmp(key, "DefaultStartLimitBurst") && parse_u64(val, &v) == 0) m->def_sl_burst = (unsigned)v;
        else if (!strcmp(key, "ShutdownTimeoutSec") && parse_span_ms(val, &v) == 0) m->shutdown_timeout_ms = v;
        else if (!strcmp(key, "ShowStatus") && parse_bool(val, &b) == 0) m->show_status = b;
        else if (!strcmp(key, "ColorOutput") && parse_bool(val, &b) == 0) m->console_log = b;
        else if (!strcmp(key, "JournalEntries") && parse_u64(val, &v) == 0 && v >= 16 && v <= 100000) m->journal_entries = (size_t)v;
        else if (!strcmp(key, "JournalFile")) { free(m->log_file); m->log_file = *val ? xstrdup(val) : NULL; }
        else if (!strcmp(key, "DefaultEnvironment")) {
                strv_t w = {0};
                split_words(val, &w);
                for (size_t i = 0; i < w.n; i++)
                        strv_push(&m->def_env, w.v[i]);
                free(w.v);
        } else
                fprintf(stderr, "serviced: %s: ignoring %s=%s\n", m->conf_path, key, val);
}

static void load_conf(manager_t *m)
{
        char *text = read_file(m->conf_path, 16 * 1024, NULL);
        if (!text)
                return;
        bool in = false;
        for (char *p = text, *nl; p && *p; p = nl ? nl + 1 : NULL) {
                nl = strchr(p, '\n');
                if (nl)
                        *nl = 0;
                char *s = str_strip(p);
                if (!*s || *s == '#' || *s == ';')
                        continue;
                if (*s == '[') {
                        in = !strncmp(s, "[Manager]", 9);
                        continue;
                }
                char *eq = strchr(s, '=');
                if (!in || !eq)
                        continue;
                *eq = 0;
                apply_conf(m, str_strip(s), str_strip(eq + 1));
        }
        free(text);
}

/* ------------------------------------------------------------------ setup */

manager_t *manager_new(void)
{
        manager_t *m = xcalloc(1, sizeof(*m));
        m->def_timeout_start = 90 * 1000;
        m->def_timeout_stop = 30 * 1000;
        m->def_restart_ms = 100;
        m->def_sl_interval = 10 * 1000;
        m->def_sl_burst = 5;
        m->shutdown_timeout_ms = 60 * 1000;
        m->journal_entries = 2048;
        m->sig_pipe[0] = m->sig_pipe[1] = -1;
        m->listen_fd = -1;
        m->console_log = true;
        m->t_start = now_ms();
        the_manager = m;
        return m;
}

static void sig_handler(int sig)
{
        int saved = errno;
        unsigned char b = (unsigned char)sig;
        if (the_manager && the_manager->sig_pipe[1] >= 0) {
                ssize_t r = write(the_manager->sig_pipe[1], &b, 1);
                (void)r;
        }
        errno = saved;
}

static void mount_one(const char *path, const char *type)
{
        mkdir(path, 0755);
        if (mount("none", path, type, 0, NULL) == 0)
                log_msg(PD_INFO, "%s mounted (%s)", path, type);
        else if (errno != EBUSY)
                log_msg(PD_WARN, "cannot mount %s: %s", path, strerror(errno));
}

static void read_cmdline(manager_t *m)
{
        char *t = read_file("/proc/cmdline", 4096, NULL);
        if (!t)
                return;
        split_words(t, &m->cmdline);
        free(t);
}

int manager_setup(manager_t *m)
{
        if (m->is_pid1) {
                mount_one("/proc", "procfs");
                mount_one("/sys", "sysfs");
                mount_one("/tmp", "tmpfs");
                mount_one("/run", "tmpfs");
        }
        if (!m->unit_dirs.n) {
                strv_pushd(&m->unit_dirs, "/etc/serviced/system");
                strv_pushd(&m->unit_dirs, "/usr/lib/serviced/system");
        }
        m->persist_dir = xstrdup(m->unit_dirs.v[0]);
        if (!m->runtime_dir)
                m->runtime_dir = xstrdup("/run/serviced");
        m->sock_path = xasprintf("%s/control", m->runtime_dir);
        if (!m->conf_path)
                m->conf_path = xstrdup("/etc/serviced/serviced.conf");
        load_conf(m);
        read_cmdline(m);
        for (size_t i = 0; i < m->cmdline.n; i++) {
                if (!strcmp(m->cmdline.v[i], "prism.debug")) m->debug = true;
                else if (!strcmp(m->cmdline.v[i], "quiet")) m->show_status = false;
        }

        if (mkdir_p(m->runtime_dir, 0755) < 0) {
                fprintf(stderr, "serviced: cannot create %s: %s\n", m->runtime_dir, strerror(errno));
                return -1;
        }
        journal_init(m);

        if (pipe(m->sig_pipe) < 0) {
                fprintf(stderr, "serviced: pipe: %s\n", strerror(errno));
                return -1;
        }
        for (int i = 0; i < 2; i++) {
                set_cloexec(m->sig_pipe[i]);
                set_nonblock(m->sig_pipe[i]);
        }
        struct sigaction sa;
        memset(&sa, 0, sizeof(sa));
        sa.sa_handler = sig_handler;
        sigemptyset(&sa.sa_mask);
        sa.sa_flags = SA_RESTART;
        static const int handled[] = {SIGCHLD, SIGTERM, SIGINT, SIGHUP, SIGUSR1, SIGUSR2};
        for (size_t i = 0; i < sizeof(handled) / sizeof(handled[0]); i++)
                sigaction(handled[i], &sa, NULL);
        signal(SIGPIPE, SIG_IGN);

        if (ctl_listen(m) < 0)
                return -1;
        log_msg(PD_INFO, "serviced %s started (%s)", SERVICED_VERSION, m->is_pid1 ? "pid 1" : "user mode");
        unit_load_all_files(m);
        return 0;
}

/* ------------------------------------------------------------------- loop */

static void reap_all(manager_t *m)
{
        for (;;) {
                int st;
                pid_t p = waitpid(-1, &st, WNOHANG);
                if (p <= 0)
                        break;
                unit_t *u = svc_find_by_pid(m, p);
                if (!u)
                        continue;           /* an orphan: reaped, nothing to say */
                journal_streams_for_pid(m, p);
                svc_sigchld(m, u, p, st);
        }
}

static void handle_signal(manager_t *m, int sig)
{
        switch (sig) {
        case SIGCHLD:
                reap_all(m);
                break;
        case SIGHUP:
                m->reload_requested = true;
                break;
        case SIGTERM:
                manager_request_shutdown(m, m->is_pid1 ? ACT_REBOOT : ACT_EXIT);
                break;
        case SIGINT:
                manager_request_shutdown(m, m->is_pid1 ? ACT_REBOOT : ACT_EXIT);
                break;
        case SIGUSR1:
                if (m->is_pid1)
                        manager_request_shutdown(m, ACT_HALT);
                else
                        m->reload_requested = true;
                break;
        case SIGUSR2:
                if (m->is_pid1)
                        manager_request_shutdown(m, ACT_POWEROFF);
                break;
        }
}

static unit_t *find_default_target(manager_t *m)
{
        for (size_t i = 0; i < m->cmdline.n; i++)
                if (str_prefix(m->cmdline.v[i], "serviced.unit=")) {
                        unit_t *u = unit_load(m, m->cmdline.v[i] + 11);
                        if (u && u->load == LOAD_LOADED)
                                return u;
                }
        unit_t *u = unit_load(m, "default.target");
        if (u && u->load == LOAD_LOADED)
                return u;
        return unit_load(m, "multi-user.target");
}

int manager_run(manager_t *m)
{
        m->startup_target = find_default_target(m);
        if (m->no_start) {
                log_msg(PD_INFO, "--no-start: default target not started");
        } else if (m->startup_target && m->startup_target->load == LOAD_LOADED) {
                char *err = NULL;
                bool noop;
                log_msg(PD_INFO, "starting %s", m->startup_target->name);
                manager_add_job(m, JOB_START, m->startup_target, MODE_REPLACE, &err, &noop);
                if (err) {
                        log_msg(PD_ERR, "cannot start %s: %s", m->startup_target->name, err);
                        free(err);
                }
        } else {
                log_msg(PD_ERR, "no default.target and no multi-user.target: nothing to start");
        }
        m->queue_dirty = true;

        struct pollfd *pfds = NULL;
        size_t cap = 0;
        while (!m->quit) {
                if (m->reload_requested) {
                        m->reload_requested = false;
                        log_msg(PD_NOTICE, "reloading unit files");
                        unit_reload_all(m);
                        unit_load_all_files(m);
                }
                while (m->queue_dirty) {
                        m->queue_dirty = false;
                        manager_run_queue(m);
                }
                shutdown_check(m);
                if (m->quit)
                        break;

                /* the poll set */
                size_t need = 2 + MAX_CLIENTS + 1;
                for (logstream_t *s = m->streams; s; s = s->next)
                        need++;
                if (need > cap) {
                        cap = need * 2;
                        pfds = xrealloc(pfds, cap * sizeof(*pfds));
                }
                size_t n = 0;
                pfds[n++] = (struct pollfd){m->sig_pipe[0], POLLIN, 0};
                if (m->listen_fd >= 0)
                        pfds[n++] = (struct pollfd){m->listen_fd, POLLIN, 0};
                for (client_t *c = m->clients; c; c = ctl_client_next(c)) {
                        short ev = POLLIN;
                        if (ctl_client_wants_write(c))
                                ev |= POLLOUT;
                        pfds[n++] = (struct pollfd){ctl_client_fd(c), ev, 0};
                }
                size_t first_stream = n;
                for (logstream_t *s = m->streams; s; s = s->next)
                        pfds[n++] = (struct pollfd){s->fd, POLLIN, 0};

                uint64_t now = now_ms(), wake = MS_INFINITY;
                for (size_t i = 0; i < m->n_units; i++) {
                        uint64_t w = svc_next_wakeup(m->units[i]);
                        if (w < wake)
                                wake = w;
                }
                if (m->shutting_down && m->shutdown_deadline < wake)
                        wake = m->shutdown_deadline;
                if (m->shutting_down && m->shutdown_kill_at && m->shutdown_kill_at < wake)
                        wake = m->shutdown_kill_at;
                int timeout = 5000;
                if (m->queue_dirty)
                        timeout = 0;
                else if (wake != MS_INFINITY)
                        timeout = wake <= now ? 0 : (wake - now > 5000 ? 5000 : (int)(wake - now));

                int pr = poll(pfds, (nfds_t)n, timeout);
                if (pr < 0 && errno != EINTR) {
                        log_msg(PD_ERR, "poll: %s", strerror(errno));
                        break;
                }

                if (pr > 0) {
                        if (pfds[0].revents & POLLIN) {
                                unsigned char buf[64];
                                ssize_t r;
                                while ((r = read(m->sig_pipe[0], buf, sizeof(buf))) > 0)
                                        for (ssize_t i = 0; i < r; i++)
                                                handle_signal(m, buf[i]);
                        }
                        /* streams first (a dying service's last words), then clients */
                        for (logstream_t *s = m->streams, *next; s; s = next) {
                                next = s->next;
                                for (size_t k = first_stream; k < n; k++)
                                        if (pfds[k].fd == s->fd && (pfds[k].revents & (POLLIN | POLLHUP | POLLERR))) {
                                                journal_stream_read(m, s);
                                                break;
                                        }
                        }
                        for (client_t *c = m->clients, *next; c; c = next) {
                                next = ctl_client_next(c);
                                int fd = ctl_client_fd(c);
                                for (size_t k = 1; k < first_stream; k++)
                                        if (pfds[k].fd == fd && pfds[k].revents) {
                                                ctl_client_io(m, c, pfds[k].revents);
                                                break;
                                        }
                        }
                        if (m->listen_fd >= 0 && pfds[1].fd == m->listen_fd && (pfds[1].revents & POLLIN))
                                ctl_accept(m);
                }

                now = now_ms();
                for (size_t i = 0; i < m->n_units; i++) {
                        uint64_t w = svc_next_wakeup(m->units[i]);
                        if (w != MS_INFINITY && w <= now)
                                svc_timer(m, m->units[i], now);
                }
        }
        free(pfds);
        return m->exit_code;
}
