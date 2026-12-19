/* SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * serviced.h -- the types shared by the PrismOS service manager.
 *
 * serviced is what systemd is to a Linux box, scaled to PrismOS: unit files
 * (.service, .target), a dependency graph with transactions and ordering,
 * a supervision state machine per service, a journal fed by the services'
 * stdout / stderr, and a control socket the `service` client talks to.
 * It runs as pid 1 (the kernel starts /usr/bin/init, which execs this
 * binary) or as an
 * ordinary supervisor (--runtime-dir / --unit-dir), which is how the host
 * test-suite drives it.  docs/SERVICES.md is the manual.
 */
#ifndef SERVICED_H
#define SERVICED_H

#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif

#include <stdarg.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <sys/types.h>

#define SERVICED_VERSION "0.1.0"

#define MS_INFINITY UINT64_MAX

/* Descriptors are scarce on PrismOS (64 per process): keep the budget. */
#define MAX_CLIENTS 8
#define CTL_LINE_MAX 1024
#define CTL_OUT_MAX (256 * 1024)
#define LOG_LINE_MAX 2048

/* ------------------------------------------------------------- util.c */

void *xmalloc(size_t n);
void *xcalloc(size_t n, size_t sz);
void *xrealloc(void *p, size_t n);
char *xstrdup(const char *s);
char *xstrndup(const char *s, size_t n);
char *xvasprintf(const char *fmt, va_list ap);
char *xasprintf(const char *fmt, ...) __attribute__((format(printf, 1, 2)));

/* A growable, always NULL-terminated vector of owned strings. */
typedef struct {
        char **v;
        size_t n;
} strv_t;

void strv_push(strv_t *s, char *owned);
void strv_pushd(strv_t *s, const char *dup);
void strv_clear(strv_t *s);
bool strv_contains(const strv_t *s, const char *x);
void strv_remove(strv_t *s, const char *x);
void strv_sort(strv_t *s);

typedef struct {
        char *s;
        size_t len, cap;
} sb_t;

void sb_init(sb_t *b);
void sb_putc(sb_t *b, char c);
void sb_putn(sb_t *b, const char *s, size_t n);
void sb_puts(sb_t *b, const char *s);
void sb_printf(sb_t *b, const char *fmt, ...) __attribute__((format(printf, 2, 3)));
char *sb_take(sb_t *b);
void sb_free(sb_t *b);

uint64_t now_ms(void);
int64_t now_real_s(void);
char *fmt_span(uint64_t ms);
char *fmt_since(uint64_t mono_ms);

char *read_file(const char *path, size_t max, size_t *len);
int mkdir_p(const char *path, mode_t mode);
bool path_exists(const char *p);
bool path_is_dir(const char *p);
bool path_is_exec(const char *p);
bool file_nonempty(const char *p);
const char *path_base(const char *p);
void set_cloexec(int fd);
void set_nonblock(int fd);

char *str_strip(char *s);
bool str_prefix(const char *s, const char *p);
bool str_suffix(const char *s, const char *p);
int parse_bool(const char *s, bool *out);
int parse_span_ms(const char *s, uint64_t *out);
int parse_u64(const char *s, uint64_t *out);
int parse_size(const char *s, uint64_t *out);
int split_words(const char *s, strv_t *out);
char *unescape_name(const char *s);

const char *signal_name(int sig);
int signal_from_name(const char *s);

bool unit_name_valid(const char *n);

enum { PD_ERR = 3, PD_WARN = 4, PD_NOTICE = 5, PD_INFO = 6, PD_DEBUG = 7 };

/* ANSI colours for the console and the service output. */
#define C_RESET "\033[0m"
#define C_BOLD "\033[1m"
#define C_DIM "\033[2m"
#define C_RED "\033[31m"
#define C_GREEN "\033[32m"
#define C_YELLOW "\033[33m"
#define C_BLUE "\033[34m"
#define C_CYAN "\033[36m"
#define C_LRED "\033[91m"
#define C_LGREEN "\033[92m"
#define C_LYELLOW "\033[93m"
#define C_WHITE "\033[97m"

/* ---------------------------------------------------------------- units */

typedef enum { UNIT_SERVICE, UNIT_TARGET, UNIT_TYPE_MAX } unit_type_t;
typedef enum { LOAD_STUB, LOAD_LOADED, LOAD_NOT_FOUND, LOAD_ERROR, LOAD_MASKED } load_state_t;

/* The relations a unit file can state, then the ones computed from them. */
typedef enum {
        D_REQUIRES, D_WANTS, D_REQUISITE, D_BINDS_TO, D_PART_OF, D_CONFLICTS,
        D_BEFORE, D_AFTER, D_ON_FAILURE,
        D_FORWARD_MAX,
        D_REQUIRED_BY = D_FORWARD_MAX, D_WANTED_BY, D_REQUISITE_OF, D_BOUND_BY,
        D_CONSISTS_OF, D_CONFLICTED_BY, D_ON_FAILURE_OF,
        D_MAX
} dep_t;

typedef enum {
        ACTIVE_INACTIVE, ACTIVE_ACTIVATING, ACTIVE_ACTIVE, ACTIVE_RELOADING,
        ACTIVE_DEACTIVATING, ACTIVE_FAILED
} active_state_t;

typedef struct unit unit_t;
typedef struct job job_t;
typedef struct manager manager_t;
typedef struct client client_t;

typedef struct {
        unit_t **v;
        size_t n, cap;
} ulist_t;

typedef enum { COND_PATH_EXISTS, COND_PATH_IS_DIR, COND_FILE_NOT_EMPTY, COND_FILE_EXEC, COND_CMDLINE } cond_kind_t;

typedef struct {
        cond_kind_t kind;
        bool negate;
        bool assertion;   /* Assert*= fails the job, Condition*= skips it */
        char *arg;
} cond_t;

/* ---- the service half of a unit ---- */

typedef enum { SVC_SIMPLE, SVC_FORKING, SVC_ONESHOT } svc_type_t;
typedef enum { RESTART_NO, RESTART_ALWAYS, RESTART_ON_SUCCESS, RESTART_ON_FAILURE, RESTART_ON_ABNORMAL, RESTART_ON_ABORT } restart_t;
typedef enum { KILL_CONTROL_GROUP, KILL_PROCESS, KILL_MIXED, KILL_NONE } kill_mode_t;
typedef enum { STDIO_NULL, STDIO_INHERIT, STDIO_TTY, STDIO_JOURNAL, STDIO_FILE, STDIO_APPEND } stdio_t;
typedef enum { EXEC_START_PRE, EXEC_START, EXEC_START_POST, EXEC_RELOAD, EXEC_STOP, EXEC_STOP_POST, EXEC_MAX } exec_phase_t;

#define EXEC_IGNORE_FAIL 0x1
#define EXEC_PRIVILEGED 0x2
#define EXEC_NO_ENVSUBST 0x4

typedef struct {
        char **argv;     /* NULL-terminated, argv[0] is the absolute path */
        char *argv0;     /* '@' prefix: what the program sees as argv[0] */
        unsigned flags;
} exec_cmd_t;

typedef struct {
        exec_cmd_t *v;
        size_t n;
} exec_list_t;

typedef struct {
        int resource;
        uint64_t soft, hard;   /* UINT64_MAX == infinity */
} rlim_cfg_t;

typedef struct {
        svc_type_t type;
        exec_list_t exec[EXEC_MAX];
        restart_t restart;
        uint64_t restart_ms;
        uint64_t timeout_start_ms, timeout_stop_ms;
        bool timeout_start_set, timeout_stop_set;
        bool remain_after_exit;
        char *pid_file;
        kill_mode_t kill_mode;
        int kill_signal;
        bool send_sigkill;
        char *user, *group;
        strv_t supp_groups;
        char *workdir;
        strv_t env;
        strv_t env_files;      /* a leading '-' means "optional" */
        int umask_val;         /* -1 = leave alone */
        stdio_t std_in, std_out, std_err;
        bool out_console, err_console;   /* journal+console */
        bool err_is_out;                 /* StandardError=inherit with a redirected stdout */
        char *out_path, *err_path;
        char *tty_path;
        char *syslog_id;
        char *runtime_dir;
        mode_t runtime_dir_mode;
        rlim_cfg_t rlim[8];
        size_t n_rlim;
        int success_codes[16];
        size_t n_success_codes;
        int success_sigs[8];
        size_t n_success_sigs;
        int noretry_codes[16];
        size_t n_noretry_codes;
} svc_cfg_t;

typedef enum {
        SVC_DEAD, SVC_START_PRE, SVC_START, SVC_START_POST, SVC_RUNNING, SVC_EXITED,
        SVC_RELOAD, SVC_STOP, SVC_STOP_SIGTERM, SVC_STOP_SIGKILL, SVC_STOP_POST,
        SVC_FAILED, SVC_AUTO_RESTART, SVC_STATE_MAX
} svc_state_t;

typedef enum {
        RES_SUCCESS, RES_EXIT_CODE, RES_SIGNAL, RES_TIMEOUT, RES_RESOURCES,
        RES_START_LIMIT, RES_EXEC, RES_PROTOCOL
} svc_result_t;

typedef struct {
        pid_t pid;
        int code;        /* CLD_EXITED / CLD_KILLED style: 1 exited, 2 killed */
        int status;
        bool valid;
        char *cmd;
} exec_status_t;

typedef struct {
        svc_state_t state;
        svc_result_t result;
        pid_t main_pid, control_pid;
        pid_t pgid;                  /* the service's process group */
        exec_phase_t ctl_phase;
        size_t ctl_index;
        bool ctl_ignore_fail;
        uint64_t deadline;           /* 0 = no timer */
        uint64_t poll_at;            /* group-empty sweep, 0 = none */
        bool stop_requested;
        bool reload_failed;
        bool main_foreign;           /* a forking daemon's pid: not our child, polled */
        bool main_ignore_fail;       /* the running main command had a '-' prefix */
        size_t main_index;           /* oneshot: which ExecStart line is running */
        unsigned n_restarts;
        uint64_t *starts;            /* ring of recent start times, StartLimit */
        size_t n_starts, cap_starts;
        exec_status_t last[EXEC_MAX];
        char *runtime_dir_made;
        int last_main_code, last_main_status;
} svc_rt_t;

typedef struct {
        svc_cfg_t cfg;
        svc_rt_t rt;
} svc_t;

struct unit {
        char *name;
        unit_type_t type;
        strv_t aliases;
        load_state_t load;
        char *fragment_path;
        char *load_error;
        strv_t dropins;
        char *description;
        bool is_template;
        char *instance;
        int n_warnings;

        strv_t dep_names[D_FORWARD_MAX];
        ulist_t deps[D_MAX];

        bool default_deps;
        bool allow_isolate, ignore_on_isolate;
        bool refuse_manual_start, refuse_manual_stop;
        uint64_t sl_interval_ms;
        unsigned sl_burst;
        bool sl_set;

        cond_t *conds;
        size_t n_conds;

        strv_t wanted_by, required_by, also, install_alias;
        char *default_instance;

        active_state_t active;
        uint64_t t_inactive_exit, t_active_enter, t_active_exit, t_inactive_enter;
        job_t *job;
        bool resolved;              /* dependency names are linked */

        svc_t *svc;                 /* UNIT_SERVICE only */
};

/* ----------------------------------------------------------------- jobs */

typedef enum { JOB_START, JOB_STOP, JOB_RELOAD, JOB_RESTART, JOB_TRY_RESTART, JOB_VERIFY_ACTIVE, JOB_NOP } job_type_t;
typedef enum { JR_DONE, JR_CANCELED, JR_TIMEOUT, JR_FAILED, JR_DEPENDENCY, JR_SKIPPED, JR_INVALID } job_result_t;
typedef enum { MODE_REPLACE, MODE_FAIL, MODE_ISOLATE, MODE_IGNORE_DEPS } job_mode_t;

typedef struct waiter {
        struct waiter *next;
        client_t *client;
} waiter_t;

struct job {
        unsigned id;
        unit_t *unit;
        job_type_t type;
        bool running;
        bool matters;           /* its failure fails the jobs that need it */
        int phase;              /* RESTART: 0 stopping, 1 starting */
        uint64_t t_enqueue;
        waiter_t *waiters;
};

/* ------------------------------------------------------------- journal */

typedef struct {
        uint64_t seq;
        uint64_t mono_ms;
        int64_t real_s;
        char *unit;
        char *ident;
        int prio;
        char *msg;
} jentry_t;

typedef struct {
        jentry_t *e;       /* ring */
        size_t cap, head, count;
        uint64_t next_seq;
        char *file;
        int fd;
        uint64_t file_bytes, file_max;
} journal_t;

typedef struct logstream {
        struct logstream *next;
        int fd;
        unit_t *unit;
        pid_t pid;
        char ident[48];
        int prio;
        bool to_console;
        char buf[LOG_LINE_MAX];
        size_t len;
} logstream_t;

/* ------------------------------------------------------------- manager */

typedef enum { ACT_NONE, ACT_EXIT, ACT_REBOOT, ACT_POWEROFF, ACT_HALT } shutdown_action_t;

struct manager {
        strv_t unit_dirs;
        char *persist_dir;
        char *runtime_dir;
        char *sock_path;
        char *conf_path;
        char *log_file;
        bool is_pid1;
        bool show_status;
        bool console_log;
        bool debug;
        bool check_mode;
        bool no_start;              /* load everything, start nothing (tests, debugging) */

        uint64_t def_timeout_start, def_timeout_stop, def_restart_ms;
        uint64_t def_sl_interval;
        unsigned def_sl_burst;
        uint64_t shutdown_timeout_ms;
        size_t journal_entries;
        strv_t def_env;
        strv_t cmdline;

        unit_t **units;
        size_t n_units, cap_units;
        unsigned next_job_id;
        bool queue_dirty;

        int sig_pipe[2];
        int listen_fd;
        client_t *clients;
        int n_clients;
        logstream_t *streams;
        journal_t journal;

        uint64_t t_start;           /* serviced's own start, monotonic ms */
        uint64_t t_boot_done;       /* the default target is up */
        unit_t *startup_target;

        shutdown_action_t action;
        bool shutting_down;
        uint64_t shutdown_deadline;
        uint64_t shutdown_kill_at;
        int shutdown_phase;
        int exit_code;
        bool reload_requested;
        bool quit;
        int console_fd;
};

extern manager_t *the_manager;

/* ------------------------------------------------------------ unit.c */

unit_t *unit_find(manager_t *m, const char *name);
unit_t *unit_load(manager_t *m, const char *name);
void unit_load_all_files(manager_t *m);
void unit_unload_config(manager_t *m, unit_t *u);
int unit_reload_all(manager_t *m);
void unit_add_dep(unit_t *a, dep_t d, unit_t *b);
bool unit_conditions_ok(manager_t *m, unit_t *u, char **why, bool *is_assert);
const char *unit_type_name(unit_type_t t);
const char *load_state_name(load_state_t s);
const char *dep_name(dep_t d);
active_state_t unit_active_state(const unit_t *u);
const char *unit_sub_state(const unit_t *u);
const char *active_state_name(active_state_t s);
const char *unit_file_state(manager_t *m, unit_t *u);
int unit_enable(manager_t *m, unit_t *u, sb_t *out, bool *changed);
int unit_disable(manager_t *m, unit_t *u, sb_t *out, bool *changed);
int unit_mask(manager_t *m, const char *name, bool mask, sb_t *out);
char *unit_expand_specifiers(const unit_t *u, const char *s, bool *ok);
int unit_check_file(manager_t *m, const char *path);

/* -------------------------------------------------------- service.c */

void svc_new(unit_t *u);
void svc_free_cfg(svc_cfg_t *c);
void svc_cfg_defaults(manager_t *m, svc_cfg_t *c);
int svc_parse_key(manager_t *m, unit_t *u, const char *key, const char *val, char **err);
int svc_validate(manager_t *m, unit_t *u, char **err);
int svc_start(manager_t *m, unit_t *u);
int svc_stop(manager_t *m, unit_t *u);
int svc_reload(manager_t *m, unit_t *u);
void svc_sigchld(manager_t *m, unit_t *u, pid_t pid, int status);
void svc_timer(manager_t *m, unit_t *u, uint64_t now);
uint64_t svc_next_wakeup(const unit_t *u);
unit_t *svc_find_by_pid(manager_t *m, pid_t pid);
int svc_kill(manager_t *m, unit_t *u, int sig, const char *who);
const char *svc_state_name(svc_state_t s);
const char *svc_result_name(svc_result_t r);
const char *svc_type_name(svc_type_t t);
const char *svc_restart_name(restart_t r);
const char *exec_phase_name(exec_phase_t p);
bool svc_has_main(const unit_t *u);
void svc_reset_failed(manager_t *m, unit_t *u);
void svc_describe_exit(const exec_status_t *e, char *buf, size_t sz);

/* ------------------------------------------------------- journal.c */

void journal_init(manager_t *m);
void journal_close(manager_t *m);
void journal_add(manager_t *m, const char *unit, int prio, const char *ident, const char *msg, bool to_console);
void journal_stream_add(manager_t *m, logstream_t *s);
void journal_stream_read(manager_t *m, logstream_t *s);
void journal_stream_free(manager_t *m, logstream_t *s);
void journal_streams_for_pid(manager_t *m, pid_t pid);
void journal_format(const jentry_t *e, sb_t *out, bool color);
const jentry_t *journal_get(const journal_t *j, size_t i);  /* 0 = oldest */

/* ------------------------------------------------------- manager.c */

void log_msg(int prio, const char *fmt, ...) __attribute__((format(printf, 2, 3)));
void con_write(manager_t *m, const char *s);
void con_status(manager_t *m, const char *tag, const char *color, const char *fmt, ...) __attribute__((format(printf, 4, 5)));

manager_t *manager_new(void);
int manager_setup(manager_t *m);
int manager_run(manager_t *m);
void manager_request_shutdown(manager_t *m, shutdown_action_t a);
void manager_wake(manager_t *m);
void unit_notify(manager_t *m, unit_t *u, active_state_t old, active_state_t now);

job_t *manager_add_job(manager_t *m, job_type_t t, unit_t *u, job_mode_t mode, char **err, bool *noop);
void manager_run_queue(manager_t *m);
void job_add_waiter(job_t *j, client_t *c);
void job_drop_client(manager_t *m, client_t *c);
const char *job_type_name(job_type_t t);
const char *job_result_name(job_result_t r);
unsigned manager_n_jobs(manager_t *m);

void unit_set_active(manager_t *m, unit_t *u, active_state_t s);

/* ----------------------------------------------------------- ctl.c */

int ctl_listen(manager_t *m);
void ctl_close(manager_t *m);
void ctl_accept(manager_t *m);
void ctl_client_io(manager_t *m, client_t *c, short revents);
void ctl_job_finished(manager_t *m, client_t *c, job_t *j, job_result_t r);
void ctl_journal_hook(manager_t *m, const jentry_t *e);
void ctl_client_free(manager_t *m, client_t *c);
bool ctl_client_wants_write(const client_t *c);
int ctl_client_fd(const client_t *c);
client_t *ctl_client_next(const client_t *c);

#endif /* SERVICED_H */
