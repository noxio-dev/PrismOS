/* SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * service.c -- the supervision state machine of one .service unit.
 *
 *   dead -> start-pre -> start -> start-post -> running -> stop -> stop-sigterm
 *        -> stop-sigkill -> stop-post -> dead | failed | auto-restart -> ...
 *
 * PrismOS has no cgroups: a service owns a process group (or a session, when
 * it has a terminal), and "all processes of the service" means that group
 * plus the pids the manager knows.  A daemon that setsid()s away is followed
 * through its PIDFile (Type=forking).
 */
#include "serviced.h"

#include <ctype.h>
#include <errno.h>
#include <fcntl.h>
#include <grp.h>
#include <pwd.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#ifndef TIOCSCTTY
#define TIOCSCTTY 0x540E
#endif

/* --------------------------------------------------------------- names */

static const char *const state_names[SVC_STATE_MAX] = {
        [SVC_DEAD] = "dead", [SVC_START_PRE] = "start-pre", [SVC_START] = "start",
        [SVC_START_POST] = "start-post", [SVC_RUNNING] = "running", [SVC_EXITED] = "exited",
        [SVC_RELOAD] = "reload", [SVC_STOP] = "stop", [SVC_STOP_SIGTERM] = "stop-sigterm",
        [SVC_STOP_SIGKILL] = "stop-sigkill", [SVC_STOP_POST] = "stop-post",
        [SVC_FAILED] = "failed", [SVC_AUTO_RESTART] = "auto-restart",
};

const char *svc_state_name(svc_state_t s)
{
        return s < SVC_STATE_MAX ? state_names[s] : "?";
}

const char *svc_result_name(svc_result_t r)
{
        static const char *const n[] = {"success", "exit-code", "signal", "timeout", "resources", "start-limit-hit", "exec", "protocol"};
        return n[r];
}

const char *svc_type_name(svc_type_t t)
{
        return t == SVC_SIMPLE ? "simple" : t == SVC_FORKING ? "forking" : "oneshot";
}

const char *svc_restart_name(restart_t r)
{
        static const char *const n[] = {"no", "always", "on-success", "on-failure", "on-abnormal", "on-abort"};
        return n[r];
}

const char *exec_phase_name(exec_phase_t p)
{
        static const char *const n[] = {"ExecStartPre", "ExecStart", "ExecStartPost", "ExecReload", "ExecStop", "ExecStopPost"};
        return n[p];
}

static active_state_t active_of(svc_state_t s)
{
        switch (s) {
        case SVC_DEAD: return ACTIVE_INACTIVE;
        case SVC_START_PRE: case SVC_START: case SVC_START_POST: case SVC_AUTO_RESTART: return ACTIVE_ACTIVATING;
        case SVC_RUNNING: case SVC_EXITED: return ACTIVE_ACTIVE;
        case SVC_RELOAD: return ACTIVE_RELOADING;
        case SVC_STOP: case SVC_STOP_SIGTERM: case SVC_STOP_SIGKILL: case SVC_STOP_POST: return ACTIVE_DEACTIVATING;
        case SVC_FAILED: return ACTIVE_FAILED;
        default: return ACTIVE_INACTIVE;
        }
}

/* --------------------------------------------------------- construction */

void svc_cfg_defaults(manager_t *m, svc_cfg_t *c)
{
        memset(c, 0, sizeof(*c));
        c->type = SVC_SIMPLE;
        c->restart = RESTART_NO;
        c->restart_ms = m->def_restart_ms;
        c->timeout_start_ms = m->def_timeout_start;
        c->timeout_stop_ms = m->def_timeout_stop;
        c->kill_mode = KILL_CONTROL_GROUP;
        c->kill_signal = SIGTERM;
        c->send_sigkill = true;
        c->umask_val = -1;
        c->std_in = STDIO_NULL;
        c->std_out = STDIO_JOURNAL;
        c->std_err = STDIO_JOURNAL;
        c->err_is_out = true;
        c->runtime_dir_mode = 0755;
}

void svc_new(unit_t *u)
{
        u->svc = xcalloc(1, sizeof(svc_t));
        svc_cfg_defaults(the_manager, &u->svc->cfg);
}

void svc_free_cfg(svc_cfg_t *c)
{
        for (int p = 0; p < EXEC_MAX; p++) {
                for (size_t i = 0; i < c->exec[p].n; i++) {
                        for (char **a = c->exec[p].v[i].argv; a && *a; a++)
                                free(*a);
                        free(c->exec[p].v[i].argv);
                        free(c->exec[p].v[i].argv0);
                }
                free(c->exec[p].v);
        }
        free(c->pid_file);
        free(c->user);
        free(c->group);
        strv_clear(&c->supp_groups);
        free(c->workdir);
        strv_clear(&c->env);
        strv_clear(&c->env_files);
        free(c->out_path);
        free(c->err_path);
        free(c->tty_path);
        free(c->syslog_id);
        free(c->runtime_dir);
        memset(c, 0, sizeof(*c));
}

/* ------------------------------------------------------------- parsing */

static int parse_exec_line(const char *val, exec_list_t *list, char **err)
{
        if (!*val) {            /* an empty assignment resets the list */
                for (size_t i = 0; i < list->n; i++) {
                        for (char **a = list->v[i].argv; a && *a; a++)
                                free(*a);
                        free(list->v[i].argv);
                        free(list->v[i].argv0);
                }
                free(list->v);
                list->v = NULL;
                list->n = 0;
                return 0;
        }
        unsigned flags = 0;
        bool at = false;
        while (*val && strchr("-@+!:", *val)) {
                switch (*val) {
                case '-': flags |= EXEC_IGNORE_FAIL; break;
                case '@': at = true; break;
                case '+': case '!': flags |= EXEC_PRIVILEGED; break;
                case ':': flags |= EXEC_NO_ENVSUBST; break;
                }
                val++;
        }
        strv_t w = {0};
        if (split_words(val, &w) < 0 || w.n == 0) {
                strv_clear(&w);
                *err = xstrdup("empty or badly quoted command line");
                return -EINVAL;
        }
        if (w.v[0][0] != '/') {
                *err = xasprintf("executable path '%s' is not absolute", w.v[0]);
                strv_clear(&w);
                return -EINVAL;
        }
        exec_cmd_t c = {0};
        c.flags = flags;
        size_t first = 0;
        if (at) {
                if (w.n < 2) {
                        strv_clear(&w);
                        *err = xstrdup("'@' needs a program and an argv[0]");
                        return -EINVAL;
                }
                c.argv0 = w.v[1];
                first = 2;
        }
        /* argv[0] is the program path; the remaining words follow it */
        strv_t a = {0};
        strv_push(&a, w.v[0]);
        for (size_t i = first ? first : 1; i < w.n; i++)
                strv_push(&a, w.v[i]);
        free(w.v);
        c.argv = a.v;
        list->v = xrealloc(list->v, (list->n + 1) * sizeof(exec_cmd_t));
        list->v[list->n++] = c;
        return 0;
}

static int parse_stdio(const char *val, stdio_t *kind, bool *console, char **path, bool allow_inherit)
{
        *console = false;
        if (!strcmp(val, "null")) *kind = STDIO_NULL;
        else if (!strcmp(val, "inherit") && allow_inherit) *kind = STDIO_INHERIT;
        else if (!strcmp(val, "tty")) *kind = STDIO_TTY;
        else if (!strcmp(val, "journal")) *kind = STDIO_JOURNAL;
        else if (!strcmp(val, "journal+console")) { *kind = STDIO_JOURNAL; *console = true; }
        else if (!strcmp(val, "console")) { *kind = STDIO_INHERIT; *console = true; }
        else if (str_prefix(val, "file:") && val[5] == '/') { *kind = STDIO_FILE; free(*path); *path = xstrdup(val + 5); }
        else if (str_prefix(val, "append:") && val[7] == '/') { *kind = STDIO_APPEND; free(*path); *path = xstrdup(val + 7); }
        else return -EINVAL;
        return 0;
}

static const struct {
        const char *key;
        int res;
} limit_keys[] = {
        {"LimitNOFILE", RLIMIT_NOFILE}, {"LimitCORE", RLIMIT_CORE}, {"LimitCPU", RLIMIT_CPU},
        {"LimitFSIZE", RLIMIT_FSIZE}, {"LimitDATA", RLIMIT_DATA}, {"LimitSTACK", RLIMIT_STACK},
        {"LimitNPROC", RLIMIT_NPROC}, {"LimitAS", RLIMIT_AS}, {NULL, 0},
};

int svc_parse_key(manager_t *m, unit_t *u, const char *key, const char *val, char **err)
{
        (void)m;
        svc_cfg_t *c = &u->svc->cfg;
        bool b;
        uint64_t v;

#define BAD(msg) do { *err = xstrdup(msg); return -EINVAL; } while (0)
        if (!strcmp(key, "Type")) {
                if (!strcmp(val, "simple") || !strcmp(val, "exec")) c->type = SVC_SIMPLE;
                else if (!strcmp(val, "forking")) c->type = SVC_FORKING;
                else if (!strcmp(val, "oneshot")) c->type = SVC_ONESHOT;
                else BAD("unknown service type (simple, forking, oneshot)");
                return 0;
        }
        static const struct { const char *k; exec_phase_t p; } ex[] = {
                {"ExecStartPre", EXEC_START_PRE}, {"ExecStart", EXEC_START},
                {"ExecStartPost", EXEC_START_POST}, {"ExecReload", EXEC_RELOAD},
                {"ExecStop", EXEC_STOP}, {"ExecStopPost", EXEC_STOP_POST}, {NULL, 0}};
        for (int i = 0; ex[i].k; i++)
                if (!strcmp(key, ex[i].k))
                        return parse_exec_line(val, &c->exec[ex[i].p], err);
        if (!strcmp(key, "Restart")) {
                static const char *const n[] = {"no", "always", "on-success", "on-failure", "on-abnormal", "on-abort"};
                for (int i = 0; i < 6; i++)
                        if (!strcmp(val, n[i])) { c->restart = (restart_t)i; return 0; }
                BAD("unknown Restart= policy");
        }
        if (!strcmp(key, "RestartSec")) { if (parse_span_ms(val, &v) < 0) BAD("bad time span"); c->restart_ms = v; return 0; }
        if (!strcmp(key, "TimeoutStartSec")) { if (parse_span_ms(val, &v) < 0) BAD("bad time span"); c->timeout_start_ms = v; c->timeout_start_set = true; return 0; }
        if (!strcmp(key, "TimeoutStopSec")) { if (parse_span_ms(val, &v) < 0) BAD("bad time span"); c->timeout_stop_ms = v; c->timeout_stop_set = true; return 0; }
        if (!strcmp(key, "TimeoutSec")) {
                if (parse_span_ms(val, &v) < 0) BAD("bad time span");
                c->timeout_start_ms = c->timeout_stop_ms = v;
                c->timeout_start_set = c->timeout_stop_set = true;
                return 0;
        }
        if (!strcmp(key, "RemainAfterExit")) { if (parse_bool(val, &b) < 0) BAD("not a boolean"); c->remain_after_exit = b; return 0; }
        if (!strcmp(key, "PIDFile")) { free(c->pid_file); c->pid_file = xstrdup(val); return 0; }
        if (!strcmp(key, "KillMode")) {
                if (!strcmp(val, "control-group")) c->kill_mode = KILL_CONTROL_GROUP;
                else if (!strcmp(val, "process")) c->kill_mode = KILL_PROCESS;
                else if (!strcmp(val, "mixed")) c->kill_mode = KILL_MIXED;
                else if (!strcmp(val, "none")) c->kill_mode = KILL_NONE;
                else BAD("unknown KillMode=");
                return 0;
        }
        if (!strcmp(key, "KillSignal")) { int s = signal_from_name(val); if (s < 0) BAD("unknown signal"); c->kill_signal = s; return 0; }
        if (!strcmp(key, "SendSIGKILL")) { if (parse_bool(val, &b) < 0) BAD("not a boolean"); c->send_sigkill = b; return 0; }
        if (!strcmp(key, "User")) { free(c->user); c->user = *val ? xstrdup(val) : NULL; return 0; }
        if (!strcmp(key, "Group")) { free(c->group); c->group = *val ? xstrdup(val) : NULL; return 0; }
        if (!strcmp(key, "SupplementaryGroups")) {
                strv_t w = {0};
                if (split_words(val, &w) < 0) BAD("bad quoting");
                for (size_t i = 0; i < w.n; i++) strv_push(&c->supp_groups, w.v[i]);
                free(w.v);
                return 0;
        }
        if (!strcmp(key, "WorkingDirectory")) { free(c->workdir); c->workdir = xstrdup(val); return 0; }
        if (!strcmp(key, "Environment")) {
                strv_t w = {0};
                if (!*val) { strv_clear(&c->env); return 0; }
                if (split_words(val, &w) < 0) BAD("bad quoting");
                for (size_t i = 0; i < w.n; i++) {
                        if (!strchr(w.v[i], '=') || w.v[i][0] == '=') { strv_clear(&w); BAD("expected VAR=value"); }
                        strv_push(&c->env, w.v[i]);
                }
                free(w.v);
                return 0;
        }
        if (!strcmp(key, "EnvironmentFile")) {
                if (!*val) { strv_clear(&c->env_files); return 0; }
                strv_pushd(&c->env_files, val);
                return 0;
        }
        if (!strcmp(key, "UMask")) {
                char *e; long x = strtol(val, &e, 8);
                if (*e || x < 0 || x > 0777) BAD("bad octal mask");
                c->umask_val = (int)x;
                return 0;
        }
        if (!strcmp(key, "StandardInput")) {
                if (!strcmp(val, "null")) c->std_in = STDIO_NULL;
                else if (!strcmp(val, "tty") || !strcmp(val, "tty-force")) c->std_in = STDIO_TTY;
                else if (!strcmp(val, "inherit")) c->std_in = STDIO_INHERIT;
                else BAD("StandardInput= is null, tty or inherit");
                return 0;
        }
        if (!strcmp(key, "StandardOutput")) {
                if (parse_stdio(val, &c->std_out, &c->out_console, &c->out_path, true) < 0) BAD("unknown output type");
                return 0;
        }
        if (!strcmp(key, "StandardError")) {
                if (!strcmp(val, "inherit")) { c->err_is_out = true; return 0; }
                c->err_is_out = false;
                if (parse_stdio(val, &c->std_err, &c->err_console, &c->err_path, false) < 0) BAD("unknown output type");
                return 0;
        }
        if (!strcmp(key, "TTYPath")) { free(c->tty_path); c->tty_path = xstrdup(val); return 0; }
        if (!strcmp(key, "SyslogIdentifier")) { free(c->syslog_id); c->syslog_id = xstrdup(val); return 0; }
        if (!strcmp(key, "RuntimeDirectory")) { free(c->runtime_dir); c->runtime_dir = *val ? xstrdup(val) : NULL; return 0; }
        if (!strcmp(key, "RuntimeDirectoryMode")) {
                char *e; long x = strtol(val, &e, 8);
                if (*e || x < 0 || x > 0777) BAD("bad octal mode");
                c->runtime_dir_mode = (mode_t)x;
                return 0;
        }
        for (int i = 0; limit_keys[i].key; i++) {
                if (strcmp(key, limit_keys[i].key)) continue;
                rlim_cfg_t *r = &c->rlim[c->n_rlim < 8 ? c->n_rlim : 7];
                char *colon = strchr(val, ':');
                char *soft = colon ? xstrndup(val, (size_t)(colon - val)) : xstrdup(val);
                uint64_t s, h;
                int ok = parse_size(soft, &s);
                free(soft);
                if (ok < 0) BAD("bad limit");
                if (colon) { if (parse_size(colon + 1, &h) < 0) BAD("bad limit"); } else h = s;
                r->resource = limit_keys[i].res; r->soft = s; r->hard = h;
                if (c->n_rlim < 8) c->n_rlim++;
                return 0;
        }
        if (!strcmp(key, "SuccessExitStatus") || !strcmp(key, "RestartPreventExitStatus")) {
                bool prevent = key[0] == 'R';
                strv_t w = {0};
                split_words(val, &w);
                for (size_t i = 0; i < w.n; i++) {
                        uint64_t code;
                        if (parse_u64(w.v[i], &code) == 0 && code < 256) {
                                if (prevent) { if (c->n_noretry_codes < 16) c->noretry_codes[c->n_noretry_codes++] = (int)code; }
                                else if (c->n_success_codes < 16) c->success_codes[c->n_success_codes++] = (int)code;
                        } else {
                                int s = signal_from_name(w.v[i]);
                                if (s < 0) { strv_clear(&w); BAD("not an exit code or signal"); }
                                if (!prevent && c->n_success_sigs < 8) c->success_sigs[c->n_success_sigs++] = s;
                        }
                }
                strv_clear(&w);
                return 0;
        }
#undef BAD
        return 1;       /* unknown key: the caller warns */
}

int svc_validate(manager_t *m, unit_t *u, char **err)
{
        (void)m;
        svc_cfg_t *c = &u->svc->cfg;
        size_t n = c->exec[EXEC_START].n;
        if (c->type == SVC_ONESHOT) {
                if (n == 0 && !c->remain_after_exit) {
                        *err = xstrdup("Type=oneshot needs ExecStart= (or RemainAfterExit=yes)");
                        return -EINVAL;
                }
                if (c->restart == RESTART_ALWAYS || c->restart == RESTART_ON_SUCCESS) {
                        *err = xstrdup("Type=oneshot cannot use Restart=always or on-success");
                        return -EINVAL;
                }
        } else if (n != 1) {
                *err = xasprintf(n ? "Type=%s allows a single ExecStart=" : "service has no ExecStart=",
                        svc_type_name(c->type));
                return -EINVAL;
        }
        if (c->std_in == STDIO_TTY && !c->tty_path) {
                *err = xstrdup("StandardInput=tty needs TTYPath=");
                return -EINVAL;
        }
        if (c->type == SVC_ONESHOT && !c->timeout_start_set)
                c->timeout_start_ms = MS_INFINITY;
        return 0;
}

/* ------------------------------------------------------- small helpers */

static svc_rt_t *RT(unit_t *u) { return &u->svc->rt; }
static svc_cfg_t *CFG(unit_t *u) { return &u->svc->cfg; }

bool svc_has_main(const unit_t *u)
{
        return u->svc && u->svc->rt.main_pid > 0;
}

static void set_state(manager_t *m, unit_t *u, svc_state_t st)
{
        svc_rt_t *r = RT(u);
        svc_state_t old = r->state;
        if (old == st)
                return;
        r->state = st;
        bool timed = st == SVC_START_PRE || st == SVC_START || st == SVC_START_POST || st == SVC_RELOAD ||
                st == SVC_STOP || st == SVC_STOP_SIGTERM || st == SVC_STOP_SIGKILL || st == SVC_STOP_POST;
        if (!timed && st != SVC_AUTO_RESTART)
                r->deadline = 0;
        if (st != SVC_STOP_SIGTERM && st != SVC_STOP_SIGKILL && st != SVC_RUNNING)
                r->poll_at = 0;
        log_msg(PD_DEBUG, "%s: %s -> %s", u->name, svc_state_name(old), svc_state_name(st));
        unit_set_active(m, u, active_of(st));
        /* RELOADING and ACTIVE share no "state change" for the manager when a
         * sub-state moves inside one active state: still wake the queue. */
        m->queue_dirty = true;
}

static uint64_t timeout_for(unit_t *u, svc_state_t st)
{
        svc_cfg_t *c = CFG(u);
        uint64_t t = (st == SVC_STOP || st == SVC_STOP_SIGTERM || st == SVC_STOP_SIGKILL || st == SVC_STOP_POST)
                ? c->timeout_stop_ms : c->timeout_start_ms;
        return t;
}

static void arm_deadline(unit_t *u, svc_state_t st)
{
        uint64_t t = timeout_for(u, st);
        RT(u)->deadline = t == MS_INFINITY ? 0 : now_ms() + (t ? t : 1);
}

static bool group_alive(pid_t pgid)
{
        if (pgid <= 1)
                return false;
        return kill(-pgid, 0) == 0 || errno == EPERM;
}

static bool pid_alive(pid_t pid)
{
        if (pid <= 1)
                return false;
        return kill(pid, 0) == 0 || errno == EPERM;
}

/* Is anything of the service still running? */
static bool svc_alive(unit_t *u)
{
        svc_rt_t *r = RT(u);
        if (r->control_pid > 0)
                return true;
        if (r->main_pid > 0 && (!r->main_foreign || pid_alive(r->main_pid)))
                return true;
        if (CFG(u)->kill_mode == KILL_CONTROL_GROUP && group_alive(r->pgid))
                return true;
        if (r->main_pid > 0 && r->main_foreign)
                return false;
        return false;
}

static void forget_group_if_empty(unit_t *u)
{
        svc_rt_t *r = RT(u);
        if (r->pgid && !group_alive(r->pgid))
                r->pgid = 0;
}

static void free_status(exec_status_t *e)
{
        free(e->cmd);
        memset(e, 0, sizeof(*e));
}

void svc_describe_exit(const exec_status_t *e, char *buf, size_t sz)
{
        if (!e->valid)
                snprintf(buf, sz, "running");
        else if (e->code == 1)
                snprintf(buf, sz, "code=exited, status=%d/%s", e->status, e->status == 0 ? "SUCCESS" : "FAILURE");
        else
                snprintf(buf, sz, "code=killed, signal=%s", signal_name(e->status));
}

static bool exit_is_clean(svc_cfg_t *c, int code, int status)
{
        if (code == 1) {
                if (status == 0)
                        return true;
                for (size_t i = 0; i < c->n_success_codes; i++)
                        if (c->success_codes[i] == status)
                                return true;
                return false;
        }
        if (status == SIGHUP || status == SIGINT || status == SIGTERM || status == SIGPIPE)
                return true;
        for (size_t i = 0; i < c->n_success_sigs; i++)
                if (c->success_sigs[i] == status)
                        return true;
        return false;
}

/* ------------------------------------------------------ the environment */

static void env_set(strv_t *env, const char *name, const char *val)
{
        size_t nl = strlen(name);
        for (size_t i = 0; i < env->n; i++)
                if (!strncmp(env->v[i], name, nl) && env->v[i][nl] == '=') {
                        free(env->v[i]);
                        env->v[i] = xasprintf("%s=%s", name, val);
                        return;
                }
        strv_push(env, xasprintf("%s=%s", name, val));
}

static void env_set_assign(strv_t *env, const char *assign)
{
        const char *eq = strchr(assign, '=');
        if (!eq)
                return;
        char *name = xstrndup(assign, (size_t)(eq - assign));
        env_set(env, name, eq + 1);
        free(name);
}

static const char *env_get(const strv_t *env, const char *name)
{
        size_t nl = strlen(name);
        for (size_t i = 0; i < env->n; i++)
                if (!strncmp(env->v[i], name, nl) && env->v[i][nl] == '=')
                        return env->v[i] + nl + 1;
        return NULL;
}

static void load_env_file(strv_t *env, const char *path)
{
        char *text = read_file(path, 64 * 1024, NULL);
        if (!text)
                return;
        for (char *p = text, *nl; p && *p; p = nl ? nl + 1 : NULL) {
                nl = strchr(p, '\n');
                if (nl)
                        *nl = 0;
                char *s = str_strip(p);
                if (!*s || *s == '#' || *s == ';' || !strchr(s, '='))
                        continue;
                char *eq = strchr(s, '=');
                *eq = 0;
                char *name = str_strip(s), *val = str_strip(eq + 1);
                size_t vl = strlen(val);
                if (vl >= 2 && (val[0] == '"' || val[0] == '\'') && val[vl - 1] == val[0]) {
                        val[vl - 1] = 0;
                        val++;
                }
                if (*name)
                        env_set(env, name, val);
        }
        free(text);
}

static strv_t build_env(manager_t *m, unit_t *u, exec_phase_t phase, struct passwd *pw)
{
        svc_cfg_t *c = CFG(u);
        svc_rt_t *r = RT(u);
        strv_t env = {0};
        env_set(&env, "PATH", "/usr/bin:/bin:/usr/sbin:/sbin");
        env_set(&env, "TERM", "prism");
        for (size_t i = 0; i < m->def_env.n; i++)
                env_set_assign(&env, m->def_env.v[i]);
        if (pw) {
                env_set(&env, "HOME", pw->pw_dir);
                env_set(&env, "USER", pw->pw_name);
                env_set(&env, "LOGNAME", pw->pw_name);
        } else if (!env_get(&env, "HOME")) {
                env_set(&env, "HOME", "/");
        }
        for (size_t i = 0; i < c->env_files.n; i++) {
                const char *f = c->env_files.v[i];
                load_env_file(&env, *f == '-' ? f + 1 : f);
        }
        for (size_t i = 0; i < c->env.n; i++)
                env_set_assign(&env, c->env.v[i]);
        if (r->main_pid > 0) {
                char b[24];
                snprintf(b, sizeof(b), "%d", (int)r->main_pid);
                env_set(&env, "MAINPID", b);
        }
        if (phase == EXEC_STOP_POST) {
                env_set(&env, "SERVICE_RESULT", svc_result_name(r->result));
                char b[24];
                if (r->last_main_code == 1) {
                        snprintf(b, sizeof(b), "%d", r->last_main_status);
                        env_set(&env, "EXIT_CODE", "exited");
                        env_set(&env, "EXIT_STATUS", b);
                } else if (r->last_main_code == 2) {
                        env_set(&env, "EXIT_CODE", "killed");
                        env_set(&env, "EXIT_STATUS", signal_name(r->last_main_status));
                }
        }
        env_set(&env, "SERVICED_UNIT", u->name);
        return env;
}

/* $VAR, ${VAR} and $$ in a command word.  A word that is exactly $VAR is
 * word-split like the systemd rule says; everything else is substituted in
 * place. */
static void expand_arg(const strv_t *env, const char *w, strv_t *out)
{
        if (w[0] == '$' && w[1] && w[1] != '$' && w[1] != '{') {
                bool simple = true;
                for (const char *p = w + 1; *p; p++)
                        if (!isalnum((unsigned char)*p) && *p != '_')
                                simple = false;
                if (simple) {
                        const char *v = env_get(env, w + 1);
                        if (v)
                                split_words(v, out);
                        return;
                }
        }
        sb_t b;
        sb_init(&b);
        for (const char *p = w; *p; p++) {
                if (*p != '$') {
                        sb_putc(&b, *p);
                        continue;
                }
                if (p[1] == '$') {
                        sb_putc(&b, '$');
                        p++;
                        continue;
                }
                const char *s = p + 1, *e;
                bool brace = *s == '{';
                if (brace)
                        s++;
                e = s;
                while (isalnum((unsigned char)*e) || *e == '_')
                        e++;
                if (e == s || (brace && *e != '}')) {
                        sb_putc(&b, '$');
                        continue;
                }
                char *name = xstrndup(s, (size_t)(e - s));
                const char *v = env_get(env, name);
                if (v)
                        sb_puts(&b, v);
                free(name);
                p = brace ? e : e - 1;
        }
        strv_push(out, sb_take(&b));
}

/* -------------------------------------------------------------- spawning */

static void child_fail(const char *what, int code)
{
        dprintf(2, "serviced: %s: %s\n", what, strerror(errno));
        _exit(code);
}

typedef struct {
        int in_fd, out_fd;   /* the ends the child dup2s onto 1 / 2 */
} pipes_t;

static int open_stdio_target(const svc_cfg_t *c, stdio_t kind, const char *path, bool console, int fallback)
{
        if (console && kind != STDIO_JOURNAL) {
                int fd = open("/dev/console", O_WRONLY | O_NOCTTY);
                return fd >= 0 ? fd : fallback;
        }
        (void)c;
        switch (kind) {
        case STDIO_NULL: return open("/dev/null", O_RDWR);
        case STDIO_FILE: return open(path, O_WRONLY | O_CREAT | O_TRUNC, 0644);
        case STDIO_APPEND: return open(path, O_WRONLY | O_CREAT | O_APPEND, 0644);
        default: return fallback;
        }
}

static int spawn_cmd(manager_t *m, unit_t *u, const exec_cmd_t *cmd, exec_phase_t phase, bool is_main, pid_t *out_pid, char **errmsg)
{
        svc_cfg_t *c = CFG(u);
        svc_rt_t *r = RT(u);
        const char *path = cmd->argv[0];

        if (!path_is_exec(path)) {
                *errmsg = xasprintf("cannot execute %s: %s", path, path_exists(path) ? "not executable" : "no such file");
                return -ENOENT;
        }

        /* credentials, resolved before the fork so a typo is a clean failure */
        struct passwd *pw = NULL;
        uid_t uid = (uid_t)-1;
        gid_t gid = (gid_t)-1;
        gid_t groups[16];
        int ngroups = 0;
        bool drop = c->user || c->group;
        if (cmd->flags & EXEC_PRIVILEGED)
                drop = false;
        if (c->user) {
                pw = getpwnam(c->user);
                if (!pw) {
                        char *e;
                        unsigned long id = strtoul(c->user, &e, 10);
                        if (*e || !*c->user) {
                                *errmsg = xasprintf("unknown user '%s'", c->user);
                                return -ESRCH;
                        }
                        uid = (uid_t)id;
                } else {
                        uid = pw->pw_uid;
                        gid = pw->pw_gid;
                }
        }
        if (c->group) {
                struct group *g = getgrnam(c->group);
                if (g) gid = g->gr_gid;
                else {
                        char *e;
                        unsigned long id = strtoul(c->group, &e, 10);
                        if (*e || !*c->group) {
                                *errmsg = xasprintf("unknown group '%s'", c->group);
                                return -ESRCH;
                        }
                        gid = (gid_t)id;
                }
        }
        for (size_t i = 0; i < c->supp_groups.n && ngroups < 16; i++) {
                struct group *g = getgrnam(c->supp_groups.v[i]);
                if (!g) {
                        *errmsg = xasprintf("unknown group '%s'", c->supp_groups.v[i]);
                        return -ESRCH;
                }
                groups[ngroups++] = g->gr_gid;
        }

        strv_t env = build_env(m, u, phase, pw);
        strv_t argv = {0};
        if (cmd->flags & EXEC_NO_ENVSUBST) {
                for (char **a = cmd->argv + 1; *a; a++)
                        strv_pushd(&argv, *a);
        } else {
                for (char **a = cmd->argv + 1; *a; a++)
                        expand_arg(&env, *a, &argv);
        }
        /* argv[0] goes in front now that the list is final */
        strv_t full = {0};
        strv_pushd(&full, cmd->argv0 ? cmd->argv0 : path);
        for (size_t i = 0; i < argv.n; i++)
                strv_push(&full, argv.v[i]);
        free(argv.v);

        /* output plumbing */
        int pipe_out[2] = {-1, -1}, pipe_err[2] = {-1, -1};
        bool out_journal = c->std_out == STDIO_JOURNAL;
        bool err_journal = c->err_is_out ? out_journal : c->std_err == STDIO_JOURNAL;
        bool split_err = err_journal && !c->err_is_out;
        if (out_journal) {
                if (pipe(pipe_out) < 0) {
                        *errmsg = xasprintf("pipe: %s", strerror(errno));
                        strv_clear(&full);
                        strv_clear(&env);
                        return -errno;
                }
                set_cloexec(pipe_out[0]);
                set_cloexec(pipe_out[1]);
        }
        if (split_err) {
                if (pipe(pipe_err) < 0) {
                        *errmsg = xasprintf("pipe: %s", strerror(errno));
                        if (pipe_out[0] >= 0) { close(pipe_out[0]); close(pipe_out[1]); }
                        strv_clear(&full);
                        strv_clear(&env);
                        return -errno;
                }
                set_cloexec(pipe_err[0]);
                set_cloexec(pipe_err[1]);
        }

        pid_t join = (r->pgid > 0 && group_alive(r->pgid)) ? r->pgid : 0;
        bool tty_in = c->std_in == STDIO_TTY;

        fflush(NULL);
        pid_t pid = fork();
        if (pid < 0) {
                *errmsg = xasprintf("fork: %s", strerror(errno));
                int e = errno;
                if (pipe_out[0] >= 0) { close(pipe_out[0]); close(pipe_out[1]); }
                if (pipe_err[0] >= 0) { close(pipe_err[0]); close(pipe_err[1]); }
                strv_clear(&full);
                strv_clear(&env);
                return -e;
        }
        if (pid == 0) {
                /* ---- the child ---- */
                sigset_t all;
                sigemptyset(&all);
                sigprocmask(SIG_SETMASK, &all, NULL);
                struct sigaction sa;
                memset(&sa, 0, sizeof(sa));
                sa.sa_handler = SIG_DFL;
                sigemptyset(&sa.sa_mask);
                for (int s = 1; s < 32; s++)
                        if (s != SIGKILL && s != SIGSTOP)
                                sigaction(s, &sa, NULL);

                if (tty_in) {
                        if (setsid() < 0 && errno != EPERM)
                                child_fail("setsid", 201);
                } else if (setpgid(0, join) < 0 && setpgid(0, 0) < 0) {
                        /* no group, no problem: the main pid is still tracked */
                }
                if (c->umask_val >= 0)
                        umask((mode_t)c->umask_val);

                int in = -1;
                if (tty_in) {
                        in = open(c->tty_path, O_RDWR);
                        if (in < 0)
                                child_fail(c->tty_path, 202);
                        ioctl(in, TIOCSCTTY, 0);
                } else if (c->std_in == STDIO_NULL) {
                        in = open("/dev/null", O_RDONLY);
                }
                if (in >= 0 && in != 0) {
                        dup2(in, 0);
                        if (in > 2)
                                close(in);
                }

                int out = 1, err = 2;
                if (tty_in && c->std_out != STDIO_JOURNAL && c->std_out != STDIO_FILE && c->std_out != STDIO_APPEND && !c->out_console) {
                        dup2(0, 1);
                        dup2(0, 2);
                } else {
                        if (out_journal) out = pipe_out[1];
                        else {
                                int fd = open_stdio_target(c, c->std_out, c->out_path, c->out_console, 1);
                                if (fd < 0) child_fail("StandardOutput", 204);
                                out = fd;
                        }
                        if (c->err_is_out) err = out;
                        else if (split_err) err = pipe_err[1];
                        else {
                                int fd = open_stdio_target(c, c->std_err, c->err_path, c->err_console, 2);
                                if (fd < 0) child_fail("StandardError", 205);
                                err = fd;
                        }
                        if (out != 1) dup2(out, 1);
                        if (err != 2) dup2(err, 2);
                        if (out > 2) close(out);
                        if (err > 2 && err != out) close(err);
                }

                if (c->workdir && chdir(c->workdir) < 0)
                        child_fail(c->workdir, 206);
                for (size_t i = 0; i < c->n_rlim; i++) {
                        struct rlimit rl;
                        rl.rlim_cur = c->rlim[i].soft == UINT64_MAX ? RLIM_INFINITY : (rlim_t)c->rlim[i].soft;
                        rl.rlim_max = c->rlim[i].hard == UINT64_MAX ? RLIM_INFINITY : (rlim_t)c->rlim[i].hard;
                        setrlimit(c->rlim[i].resource, &rl);
                }
                if (drop) {
                        if (ngroups || gid != (gid_t)-1)
                                setgroups((size_t)ngroups, groups);
                        if (gid != (gid_t)-1 && setgid(gid) < 0)
                                child_fail("setgid", 207);
                        if (uid != (uid_t)-1 && setuid(uid) < 0)
                                child_fail("setuid", 208);
                }
                execve(path, full.v, env.v);
                child_fail(path, 203);
        }

        /* ---- the parent ---- */
        if (join == 0 && !tty_in)
                r->pgid = pid;
        else if (tty_in)
                r->pgid = pid;
        if (pipe_out[1] >= 0) close(pipe_out[1]);
        if (pipe_err[1] >= 0) close(pipe_err[1]);
        if (pipe_out[0] >= 0) {
                logstream_t *s = xcalloc(1, sizeof(*s));
                s->fd = pipe_out[0];
                s->unit = u;
                s->pid = pid;
                s->prio = PD_INFO;
                s->to_console = c->out_console;
                snprintf(s->ident, sizeof(s->ident), "%s", c->syslog_id ? c->syslog_id : path_base(path));
                journal_stream_add(m, s);
        }
        if (pipe_err[0] >= 0) {
                logstream_t *s = xcalloc(1, sizeof(*s));
                s->fd = pipe_err[0];
                s->unit = u;
                s->pid = pid;
                s->prio = PD_WARN;
                s->to_console = c->err_console;
                snprintf(s->ident, sizeof(s->ident), "%s", c->syslog_id ? c->syslog_id : path_base(path));
                journal_stream_add(m, s);
        }
        (void)is_main;
        strv_clear(&full);
        strv_clear(&env);
        *out_pid = pid;
        return 0;
}

/* --------------------------------------------------------- control runs */

static void record_spawn(unit_t *u, exec_phase_t phase, pid_t pid, const exec_cmd_t *cmd)
{
        exec_status_t *e = &RT(u)->last[phase];
        free_status(e);
        e->pid = pid;
        e->cmd = xstrdup(cmd->argv[0]);
}

static void enter_dead(manager_t *m, unit_t *u, svc_result_t res);
static void enter_stop_post(manager_t *m, unit_t *u, svc_result_t res);
static void enter_signal(manager_t *m, unit_t *u, svc_state_t st, svc_result_t res);
static void enter_start(manager_t *m, unit_t *u);
static void enter_start_post(manager_t *m, unit_t *u);
static void enter_running(manager_t *m, unit_t *u);

static void note_result(unit_t *u, svc_result_t res)
{
        if (RT(u)->result == RES_SUCCESS)
                RT(u)->result = res;
}

static svc_state_t phase_state(exec_phase_t p)
{
        switch (p) {
        case EXEC_START_PRE: return SVC_START_PRE;
        case EXEC_START_POST: return SVC_START_POST;
        case EXEC_RELOAD: return SVC_RELOAD;
        case EXEC_STOP: return SVC_STOP;
        default: return SVC_STOP_POST;
        }
}

static void phase_complete(manager_t *m, unit_t *u, exec_phase_t phase, bool ok);

/* Run command `idx` of a control phase, skipping the ones that cannot run
 * because of a '-' prefix; completes the phase when the list is exhausted. */
static void ctl_run(manager_t *m, unit_t *u, exec_phase_t phase, size_t idx)
{
        svc_rt_t *r = RT(u);
        exec_list_t *l = &CFG(u)->exec[phase];
        r->ctl_phase = phase;
        for (; idx < l->n; idx++) {
                exec_cmd_t *cmd = &l->v[idx];
                char *msg = NULL;
                pid_t pid;
                int rc = spawn_cmd(m, u, cmd, phase, false, &pid, &msg);
                if (rc == 0) {
                        r->ctl_index = idx;
                        r->ctl_ignore_fail = cmd->flags & EXEC_IGNORE_FAIL;
                        r->control_pid = pid;
                        record_spawn(u, phase, pid, cmd);
                        return;
                }
                if (cmd->flags & EXEC_IGNORE_FAIL) {
                        log_msg(PD_INFO, "%s: %s (ignored)", u->name, msg);
                        free(msg);
                        continue;
                }
                log_msg(PD_ERR, "%s: %s: %s", u->name, exec_phase_name(phase), msg);
                free(msg);
                note_result(u, RES_EXEC);
                phase_complete(m, u, phase, false);
                return;
        }
        phase_complete(m, u, phase, true);
}

static void ctl_begin(manager_t *m, unit_t *u, exec_phase_t phase)
{
        svc_state_t st = phase_state(phase);
        set_state(m, u, st);
        arm_deadline(u, st);
        ctl_run(m, u, phase, 0);
}

/* A control phase ended.  ok == false means a command failed for real. */
static void phase_complete(manager_t *m, unit_t *u, exec_phase_t phase, bool ok)
{
        svc_rt_t *r = RT(u);
        switch (phase) {
        case EXEC_START_PRE:
                if (ok) enter_start(m, u);
                else enter_signal(m, u, SVC_STOP_SIGTERM, RES_SUCCESS);   /* result already set */
                break;
        case EXEC_START_POST:
                if (ok) enter_running(m, u);
                else enter_signal(m, u, SVC_STOP_SIGTERM, RES_SUCCESS);
                break;
        case EXEC_RELOAD:
                r->reload_failed = !ok;
                if (!ok)
                        log_msg(PD_WARN, "%s: reload failed", u->name);
                set_state(m, u, SVC_RUNNING);
                break;
        case EXEC_STOP:
                enter_signal(m, u, SVC_STOP_SIGTERM, RES_SUCCESS);
                break;
        case EXEC_STOP_POST:
                enter_dead(m, u, RES_SUCCESS);
                break;
        default:
                break;
        }
}

static void control_exited(manager_t *m, unit_t *u, int code, int status)
{
        svc_rt_t *r = RT(u);
        exec_phase_t phase = r->ctl_phase;
        bool ok = exit_is_clean(CFG(u), code, status) || r->ctl_ignore_fail;
        r->control_pid = 0;
        /* A timeout or a stop request killed it: the state machine already moved. */
        if (phase_state(phase) != r->state)
                return;
        if (!ok) {
                note_result(u, code == 1 ? RES_EXIT_CODE : RES_SIGNAL);
                phase_complete(m, u, phase, false);
                return;
        }
        ctl_run(m, u, phase, r->ctl_index + 1);
}

/* ----------------------------------------------------------- stage moves */

static void enter_dead(manager_t *m, unit_t *u, svc_result_t res)
{
        svc_rt_t *r = RT(u);
        svc_cfg_t *c = CFG(u);
        note_result(u, res);
        r->control_pid = 0;
        r->main_pid = 0;
        r->main_foreign = false;
        r->deadline = 0;
        r->poll_at = 0;
        forget_group_if_empty(u);
        if (r->runtime_dir_made) {
                /* the directory is the service's own: drop it unless it comes back at once */
                r->runtime_dir_made = NULL;
        }

        svc_result_t result = r->result;
        bool restart = false;
        if (!r->stop_requested && !m->shutting_down && c->restart != RESTART_NO && result != RES_START_LIMIT) {
                bool prevented = false;
                if (r->last_main_code == 1)
                        for (size_t i = 0; i < c->n_noretry_codes; i++)
                                if (c->noretry_codes[i] == r->last_main_status)
                                        prevented = true;
                bool failure = result != RES_SUCCESS;
                bool signal = result == RES_SIGNAL;
                bool abnormal = signal || result == RES_TIMEOUT;
                switch (c->restart) {
                case RESTART_ALWAYS: restart = true; break;
                case RESTART_ON_SUCCESS: restart = !failure; break;
                case RESTART_ON_FAILURE: restart = failure; break;
                case RESTART_ON_ABNORMAL: restart = abnormal; break;
                case RESTART_ON_ABORT: restart = signal; break;
                default: break;
                }
                if (prevented)
                        restart = false;
        }
        if (restart) {
                log_msg(PD_INFO, "%s: scheduled restart in %llums (result: %s)", u->name,
                        (unsigned long long)c->restart_ms, svc_result_name(result));
                r->deadline = now_ms() + c->restart_ms;
                if (r->deadline == 0)
                        r->deadline = 1;
                set_state(m, u, SVC_AUTO_RESTART);
                return;
        }
        set_state(m, u, result == RES_SUCCESS ? SVC_DEAD : SVC_FAILED);
}

static void enter_stop_post(manager_t *m, unit_t *u, svc_result_t res)
{
        note_result(u, res);
        RT(u)->main_pid = 0;
        if (CFG(u)->exec[EXEC_STOP_POST].n)
                ctl_begin(m, u, EXEC_STOP_POST);
        else
                enter_dead(m, u, RES_SUCCESS);
}

static void kill_pid(pid_t pid, int sig)
{
        if (pid > 1)
                kill(pid, sig);
}

static int signal_service(unit_t *u, int sig, bool whole_group)
{
        svc_rt_t *r = RT(u);
        svc_cfg_t *c = CFG(u);
        int n = 0;
        if (r->control_pid > 0) { kill_pid(r->control_pid, sig); n++; }
        if (r->main_pid > 0) { kill_pid(r->main_pid, sig); n++; }
        if (whole_group && r->pgid > 1 && group_alive(r->pgid)) {
                kill(-r->pgid, sig);
                n++;
        }
        (void)c;
        return n;
}

static void enter_signal(manager_t *m, unit_t *u, svc_state_t st, svc_result_t res)
{
        svc_rt_t *r = RT(u);
        svc_cfg_t *c = CFG(u);
        note_result(u, res);

        bool group = c->kill_mode == KILL_CONTROL_GROUP;
        int sig;
        if (st == SVC_STOP_SIGTERM) {
                sig = c->kill_signal;
        } else {
                sig = SIGKILL;
                if (!c->send_sigkill) {
                        enter_stop_post(m, u, RES_SUCCESS);
                        return;
                }
                group = group || c->kill_mode == KILL_MIXED;
        }
        if (c->kill_mode == KILL_NONE) {
                enter_stop_post(m, u, RES_SUCCESS);
                return;
        }
        /* KillMode=mixed: TERM the main process, KILL the group. */
        bool whole = group;
        if (c->kill_mode == KILL_MIXED && st == SVC_STOP_SIGTERM)
                whole = false;

        int sent = signal_service(u, sig, whole);
        if (sent && (c->kill_mode != KILL_PROCESS || r->main_pid > 0 || r->control_pid > 0)) {
                if (sig != SIGKILL && c->kill_signal != SIGCONT) {
                        /* a stopped process only sees TERM once continued */
                        if (r->main_pid > 0) kill_pid(r->main_pid, SIGCONT);
                        if (whole && r->pgid > 1) kill(-r->pgid, SIGCONT);
                }
                set_state(m, u, st);
                arm_deadline(u, st);
                r->poll_at = now_ms() + 50;
                /* everything may already be gone */
                if (!svc_alive(u)) {
                        if (st == SVC_STOP_SIGTERM || st == SVC_STOP_SIGKILL)
                                enter_stop_post(m, u, RES_SUCCESS);
                }
                return;
        }
        enter_stop_post(m, u, RES_SUCCESS);
}

static void enter_running(manager_t *m, unit_t *u)
{
        svc_rt_t *r = RT(u);
        svc_cfg_t *c = CFG(u);
        r->reload_failed = false;
        if (c->type == SVC_ONESHOT || (r->main_pid == 0 && !group_alive(r->pgid))) {
                /* a oneshot, or a forking service that left nothing behind */
                if (c->remain_after_exit) {
                        r->main_pid = 0;
                        set_state(m, u, SVC_EXITED);
                } else {
                        enter_signal(m, u, SVC_STOP_SIGTERM, RES_SUCCESS);
                }
                return;
        }
        set_state(m, u, SVC_RUNNING);
        r->deadline = 0;
        if (r->main_pid == 0 || r->main_foreign)
                r->poll_at = now_ms() + 250;
}

static void enter_start_post(manager_t *m, unit_t *u)
{
        if (CFG(u)->exec[EXEC_START_POST].n)
                ctl_begin(m, u, EXEC_START_POST);
        else
                enter_running(m, u);
}

static int start_main_cmd(manager_t *m, unit_t *u, size_t idx)
{
        svc_rt_t *r = RT(u);
        exec_cmd_t *cmd = &CFG(u)->exec[EXEC_START].v[idx];
        char *msg = NULL;
        pid_t pid;
        int rc = spawn_cmd(m, u, cmd, EXEC_START, true, &pid, &msg);
        if (rc < 0) {
                log_msg(PD_ERR, "%s: ExecStart: %s", u->name, msg);
                free(msg);
                return rc;
        }
        r->main_pid = pid;
        r->main_index = idx;
        r->main_ignore_fail = cmd->flags & EXEC_IGNORE_FAIL;
        r->main_foreign = false;
        record_spawn(u, EXEC_START, pid, cmd);
        return 0;
}

static void enter_start(manager_t *m, unit_t *u)
{
        svc_cfg_t *c = CFG(u);
        svc_rt_t *r = RT(u);
        if (c->exec[EXEC_START].n == 0) {          /* oneshot with RemainAfterExit only */
                enter_start_post(m, u);
                return;
        }
        if (start_main_cmd(m, u, 0) < 0) {
                note_result(u, RES_EXEC);
                enter_signal(m, u, SVC_STOP_SIGTERM, RES_SUCCESS);
                return;
        }
        if (c->type == SVC_SIMPLE) {
                set_state(m, u, SVC_START_POST);
                r->deadline = 0;
                if (c->exec[EXEC_START_POST].n)
                        ctl_begin(m, u, EXEC_START_POST);
                else
                        enter_running(m, u);
        } else {
                set_state(m, u, SVC_START);
                arm_deadline(u, SVC_START);
        }
}

static void make_runtime_dir(unit_t *u)
{
        svc_cfg_t *c = CFG(u);
        if (!c->runtime_dir)
                return;
        char *base = c->runtime_dir[0] == '/' ? xstrdup(c->runtime_dir)
                : xasprintf("%s/%s", the_manager->runtime_dir, c->runtime_dir);
        if (mkdir_p(base, c->runtime_dir_mode) == 0) {
                chmod(base, c->runtime_dir_mode);
                if (c->user) {
                        struct passwd *pw = getpwnam(c->user);
                        if (pw)
                                if (chown(base, pw->pw_uid, pw->pw_gid) < 0)
                                log_msg(PD_DEBUG, "%s: chown %s: %s", u->name, base, strerror(errno));
                }
        } else {
                log_msg(PD_WARN, "%s: cannot create runtime directory %s: %s", u->name, base, strerror(errno));
        }
        free(base);
        RT(u)->runtime_dir_made = (char *)c->runtime_dir;   /* marker only, never freed */
}

/* ------------------------------------------------------------ main exits */

static bool read_pidfile(unit_t *u, pid_t *out)
{
        const char *pf = CFG(u)->pid_file;
        if (!pf)
                return false;
        char *t = read_file(pf, 64, NULL);
        if (!t)
                return false;
        uint64_t v;
        bool ok = parse_u64(str_strip(t), &v) == 0 && v > 1 && v < 0x7fffffff;
        free(t);
        if (ok)
                *out = (pid_t)v;
        return ok;
}

static void main_exited(manager_t *m, unit_t *u, int code, int status)
{
        svc_rt_t *r = RT(u);
        svc_cfg_t *c = CFG(u);
        bool clean = exit_is_clean(c, code, status);
        svc_result_t res = clean ? RES_SUCCESS : (code == 1 ? RES_EXIT_CODE : RES_SIGNAL);
        r->main_pid = 0;
        r->main_foreign = false;
        r->last_main_code = code;
        r->last_main_status = status;

        switch (r->state) {
        case SVC_START:
                if (!clean && !r->main_ignore_fail) {
                        note_result(u, res);
                        enter_signal(m, u, SVC_STOP_SIGTERM, RES_SUCCESS);
                        return;
                }
                if (c->type == SVC_ONESHOT) {
                        if (r->main_index + 1 < c->exec[EXEC_START].n) {
                                if (start_main_cmd(m, u, r->main_index + 1) < 0) {
                                        note_result(u, RES_EXEC);
                                        enter_signal(m, u, SVC_STOP_SIGTERM, RES_SUCCESS);
                                }
                                return;
                        }
                        enter_start_post(m, u);
                        return;
                }
                /* forking: the parent returned, the daemon lives on */
                if (c->pid_file) {
                        pid_t p;
                        if (!read_pidfile(u, &p)) {
                                log_msg(PD_ERR, "%s: PIDFile %s not readable after start", u->name, c->pid_file);
                                note_result(u, RES_PROTOCOL);
                                enter_signal(m, u, SVC_STOP_SIGTERM, RES_SUCCESS);
                                return;
                        }
                        r->main_pid = p;
                        r->main_foreign = true;
                }
                enter_start_post(m, u);
                return;
        case SVC_START_POST:
        case SVC_RELOAD:
                note_result(u, res);
                if (r->control_pid > 0)
                        kill_pid(r->control_pid, SIGTERM);
                enter_signal(m, u, SVC_STOP_SIGTERM, RES_SUCCESS);
                return;
        case SVC_RUNNING:
                if (clean && c->remain_after_exit) {
                        set_state(m, u, SVC_EXITED);
                        return;
                }
                enter_signal(m, u, SVC_STOP_SIGTERM, res);
                return;
        case SVC_STOP:
                return;           /* ExecStop still runs; the main died on its own */
        case SVC_STOP_SIGTERM:
        case SVC_STOP_SIGKILL:
                if (!r->stop_requested && !clean)
                        note_result(u, res);
                if (!svc_alive(u))
                        enter_stop_post(m, u, RES_SUCCESS);
                return;
        default:
                return;
        }
}

void svc_sigchld(manager_t *m, unit_t *u, pid_t pid, int status)
{
        svc_rt_t *r = RT(u);
        int code = WIFEXITED(status) ? 1 : 2;
        int st = WIFEXITED(status) ? WEXITSTATUS(status) : WTERMSIG(status);
        if (pid == r->control_pid) {
                exec_status_t *e = &r->last[r->ctl_phase];
                e->code = code; e->status = st; e->valid = true;
                control_exited(m, u, code, st);
        } else if (pid == r->main_pid) {
                exec_status_t *e = &r->last[EXEC_START];
                e->code = code; e->status = st; e->valid = true;
                main_exited(m, u, code, st);
        }
        /* a stop-state group may have emptied with this exit */
        if ((r->state == SVC_STOP_SIGTERM || r->state == SVC_STOP_SIGKILL) && !svc_alive(u))
                enter_stop_post(m, u, RES_SUCCESS);
}

unit_t *svc_find_by_pid(manager_t *m, pid_t pid)
{
        for (size_t i = 0; i < m->n_units; i++) {
                unit_t *u = m->units[i];
                if (u->svc && (u->svc->rt.main_pid == pid || u->svc->rt.control_pid == pid))
                        return u;
        }
        return NULL;
}

/* ---------------------------------------------------------------- timers */

uint64_t svc_next_wakeup(const unit_t *u)
{
        if (!u->svc)
                return MS_INFINITY;
        uint64_t t = MS_INFINITY;
        if (u->svc->rt.deadline && u->svc->rt.deadline < t)
                t = u->svc->rt.deadline;
        if (u->svc->rt.poll_at && u->svc->rt.poll_at < t)
                t = u->svc->rt.poll_at;
        return t;
}

void svc_timer(manager_t *m, unit_t *u, uint64_t now)
{
        svc_rt_t *r = RT(u);
        if (r->deadline && now >= r->deadline) {
                r->deadline = 0;
                switch (r->state) {
                case SVC_START_PRE: case SVC_START: case SVC_START_POST: case SVC_RELOAD:
                        log_msg(PD_ERR, "%s: %s timed out, terminating", u->name, svc_state_name(r->state));
                        note_result(u, RES_TIMEOUT);
                        enter_signal(m, u, SVC_STOP_SIGTERM, RES_SUCCESS);
                        break;
                case SVC_STOP:
                        log_msg(PD_WARN, "%s: ExecStop timed out", u->name);
                        if (r->control_pid > 0) kill_pid(r->control_pid, SIGKILL);
                        r->control_pid = 0;
                        note_result(u, RES_TIMEOUT);
                        enter_signal(m, u, SVC_STOP_SIGTERM, RES_SUCCESS);
                        break;
                case SVC_STOP_SIGTERM:
                        log_msg(PD_WARN, "%s: stop timed out, sending SIGKILL", u->name);
                        note_result(u, RES_TIMEOUT);
                        enter_signal(m, u, SVC_STOP_SIGKILL, RES_SUCCESS);
                        break;
                case SVC_STOP_SIGKILL:
                        log_msg(PD_ERR, "%s: processes survived SIGKILL, giving up on them", u->name);
                        note_result(u, RES_TIMEOUT);
                        r->pgid = 0;
                        enter_stop_post(m, u, RES_SUCCESS);
                        break;
                case SVC_STOP_POST:
                        log_msg(PD_WARN, "%s: ExecStopPost timed out", u->name);
                        if (r->control_pid > 0) kill_pid(r->control_pid, SIGKILL);
                        r->control_pid = 0;
                        enter_dead(m, u, RES_TIMEOUT);
                        break;
                case SVC_AUTO_RESTART: {
                        char *err = NULL;
                        bool noop;
                        r->n_restarts++;
                        r->stop_requested = false;
                        job_t *j = manager_add_job(m, JOB_START, u, MODE_REPLACE, &err, &noop);
                        (void)j;
                        if (err) {
                                log_msg(PD_ERR, "%s: automatic restart failed: %s", u->name, err);
                                free(err);
                                set_state(m, u, SVC_FAILED);
                        }
                        break;
                }
                default:
                        break;
                }
                return;
        }
        if (r->poll_at && now >= r->poll_at) {
                r->poll_at = 0;
                if (r->state == SVC_STOP_SIGTERM || r->state == SVC_STOP_SIGKILL) {
                        if (!svc_alive(u))
                                enter_stop_post(m, u, RES_SUCCESS);
                        else
                                r->poll_at = now + 50;
                } else if (r->state == SVC_RUNNING) {
                        /* a daemon that is not our child, or a group-tracked service */
                        bool gone;
                        if (r->main_pid > 0 && r->main_foreign)
                                gone = !pid_alive(r->main_pid);
                        else
                                gone = r->main_pid == 0 && !group_alive(r->pgid);
                        if (gone) {
                                r->main_pid = 0;
                                if (CFG(u)->remain_after_exit)
                                        set_state(m, u, SVC_EXITED);
                                else
                                        enter_signal(m, u, SVC_STOP_SIGTERM, RES_SUCCESS);
                        } else {
                                r->poll_at = now + 250;
                        }
                }
        }
}

/* --------------------------------------------------------- the operations */

static bool start_limit_hit(manager_t *m, unit_t *u)
{
        svc_rt_t *r = RT(u);
        (void)m;
        if (u->sl_interval_ms == 0 || u->sl_burst == 0)
                return false;
        uint64_t now = now_ms();
        size_t j = 0;
        for (size_t i = 0; i < r->n_starts; i++)
                if (now - r->starts[i] < u->sl_interval_ms)
                        r->starts[j++] = r->starts[i];
        r->n_starts = j;
        if (r->n_starts >= u->sl_burst)
                return true;
        if (r->n_starts == r->cap_starts) {
                r->cap_starts = r->cap_starts ? r->cap_starts * 2 : 8;
                r->starts = xrealloc(r->starts, r->cap_starts * sizeof(uint64_t));
        }
        r->starts[r->n_starts++] = now;
        return false;
}

int svc_start(manager_t *m, unit_t *u)
{
        svc_rt_t *r = RT(u);
        switch (r->state) {
        case SVC_START_PRE: case SVC_START: case SVC_START_POST: case SVC_RUNNING:
        case SVC_EXITED: case SVC_RELOAD:
                return 0;
        case SVC_STOP: case SVC_STOP_SIGTERM: case SVC_STOP_SIGKILL: case SVC_STOP_POST:
                return -EAGAIN;
        case SVC_DEAD: case SVC_FAILED: case SVC_AUTO_RESTART:
                break;
        default:
                return -EINVAL;
        }
        bool was_auto = r->state == SVC_AUTO_RESTART;
        if (start_limit_hit(m, u)) {
                log_msg(PD_ERR, "%s: start request repeated too quickly, refusing to start", u->name);
                r->result = RES_START_LIMIT;
                r->deadline = 0;
                set_state(m, u, SVC_FAILED);
                return -ECANCELED;
        }
        r->result = RES_SUCCESS;
        r->stop_requested = false;
        r->reload_failed = false;
        r->control_pid = r->main_pid = 0;
        r->main_foreign = false;
        r->deadline = 0;
        if (!was_auto)
                r->n_restarts = 0;
        for (int p = 0; p < EXEC_MAX; p++)
                if (p != EXEC_START_PRE && p != EXEC_START)
                        free_status(&r->last[p]);
        make_runtime_dir(u);
        if (CFG(u)->exec[EXEC_START_PRE].n)
                ctl_begin(m, u, EXEC_START_PRE);
        else
                enter_start(m, u);
        return 0;
}

int svc_stop(manager_t *m, unit_t *u)
{
        svc_rt_t *r = RT(u);
        r->stop_requested = true;
        switch (r->state) {
        case SVC_DEAD: case SVC_FAILED:
                return 0;
        case SVC_AUTO_RESTART:
                r->deadline = 0;
                set_state(m, u, r->result == RES_SUCCESS ? SVC_DEAD : SVC_FAILED);
                return 0;
        case SVC_START_PRE: case SVC_START: case SVC_START_POST: case SVC_RELOAD:
                if (r->control_pid > 0) {
                        kill_pid(r->control_pid, SIGKILL);
                        r->control_pid = 0;
                }
                enter_signal(m, u, SVC_STOP_SIGTERM, RES_SUCCESS);
                return 0;
        case SVC_RUNNING: case SVC_EXITED:
                if (CFG(u)->exec[EXEC_STOP].n)
                        ctl_begin(m, u, EXEC_STOP);
                else
                        enter_signal(m, u, SVC_STOP_SIGTERM, RES_SUCCESS);
                return 0;
        case SVC_STOP_SIGTERM:
                /* a second stop request while waiting: escalate */
                if (CFG(u)->send_sigkill)
                        enter_signal(m, u, SVC_STOP_SIGKILL, RES_SUCCESS);
                return 0;
        default:
                return 0;
        }
}

int svc_reload(manager_t *m, unit_t *u)
{
        svc_rt_t *r = RT(u);
        if (r->state != SVC_RUNNING)
                return r->state == SVC_EXITED ? 0 : -ENOEXEC;
        if (!CFG(u)->exec[EXEC_RELOAD].n)
                return -EOPNOTSUPP;
        ctl_begin(m, u, EXEC_RELOAD);
        return 0;
}

void svc_reset_failed(manager_t *m, unit_t *u)
{
        svc_rt_t *r = RT(u);
        r->n_starts = 0;
        if (r->state == SVC_FAILED) {
                r->result = RES_SUCCESS;
                set_state(m, u, SVC_DEAD);
        }
}

int svc_kill(manager_t *m, unit_t *u, int sig, const char *who)
{
        (void)m;
        svc_rt_t *r = RT(u);
        int n = 0;
        bool all = !who || !strcmp(who, "all");
        if ((all || !strcmp(who, "main")) && r->main_pid > 0) { kill_pid(r->main_pid, sig); n++; }
        if ((all || !strcmp(who, "control")) && r->control_pid > 0) { kill_pid(r->control_pid, sig); n++; }
        if (all && r->pgid > 1 && group_alive(r->pgid)) { kill(-r->pgid, sig); n++; }
        return n ? 0 : -ESRCH;
}
