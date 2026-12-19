/* SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * service -- the command line of the PrismOS service manager (serviced).
 *
 * FreeBSD-style first: `service <unit> <action>` (sshd restart), `service
 * -e` (the enabled services), `service -l` (every unit file), `service -R`
 * (restart the running ones), `service <unit> rcvar`.  The unit's .service
 * suffix is optional.  The full systemctl-like grammar (service status
 * sshd.service, journal, analyze, ...) still works: commands and units may
 * come in either order.  It turns its arguments into one request line,
 * sends it over the control socket, prints the answer and exits with the
 * status the daemon gives.  Protocol: see usr/pkg/serviced/src/ctl.c.
 */
#include <errno.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

#define DEFAULT_SOCKET "/run/serviced/control"
#define MAXREQ 1000

static void usage(FILE *f)
{
        fputs(
"usage: service UNIT [COMMAND [ARGS...]]      FreeBSD order\n"
"       service COMMAND [UNIT...]             systemctl-style order\n"
"       service -e | -l | -R | -h\n"
"\n"
"FreeBSD-style:\n"
"  service sshd restart        == service restart sshd.service\n"
"  service sshd                status of sshd.service\n"
"  service sshd rcvar          the enabled answer, rc.conf style\n"
"  service -e                  list the enabled services\n"
"  service -l                  list every unit file\n"
"  service -R                  restart every running service\n"
"\n"
"Units:\n"
"  list-units [PATTERN...]       units in memory (--all, --failed, -t TYPE)\n"
"  list-unit-files               unit files and whether they are enabled\n"
"  list-jobs                     queued jobs\n"
"  list-dependencies [UNIT]      the dependency tree (--reverse, --all)\n"
"  status [UNIT...]              state of a unit, or of the whole manager\n"
"  show UNIT [-p PROP,...]       machine-readable properties\n"
"  cat UNIT                      the unit file and its drop-ins\n"
"  is-active | is-failed | is-enabled UNIT...\n"
"\n"
"Control (root only):\n"
"  start | stop | restart | try-restart | reload | reload-or-restart UNIT...\n"
"  isolate TARGET | rescue | default\n"
"  enable | disable UNIT... [--now]    mask | unmask UNIT...\n"
"  kill UNIT [--signal=SIG] [--kill-who=main|control|all]\n"
"  reset-failed [UNIT...]    daemon-reload    get-default    set-default TARGET\n"
"  poweroff | reboot | halt\n"
"\n"
"Journal and boot:\n"
"  journal [-u UNIT] [-n LINES] [-p PRIO] [-f]\n"
"  analyze [time | blame | critical-chain [UNIT]]\n"
"\n"
"Other:\n"
"  verify FILE...                lint unit files (runs serviced --check)\n"
"  version | ping\n"
"\n"
"Options:\n"
"  --no-block        do not wait for the job to finish\n"
"  -a, --all         include inactive units          --failed   only failed units\n"
"  -t, --type=TYPE   service or target               --reverse  reverse dependencies\n"
"  -s, --signal=SIG  signal for kill                 --no-color\n"
"  --socket=PATH     control socket (or $SERVICED_SOCKET), default " DEFAULT_SOCKET "\n",
                f);
}

static void die(const char *msg)
{
        fprintf(stderr, "service: %s\n", msg);
        exit(1);
}

static void add_word(char *req, size_t *len, const char *w)
{
        size_t l = strlen(w);
        if (*len + l + 2 >= MAXREQ)
                die("command line too long");
        if (*len)
                req[(*len)++] = ' ';
        /* words never contain blanks for the daemon: refuse rather than split */
        if (strpbrk(w, " \t\n\"'\\"))
                die("arguments with spaces or quotes are not supported");
        memcpy(req + *len, w, l);
        *len += l;
        req[*len] = 0;
}

static int connect_ctl(const char *path)
{
        int fd = socket(AF_UNIX, SOCK_STREAM, 0);
        if (fd < 0)
                die("socket failed");
        struct sockaddr_un sa;
        memset(&sa, 0, sizeof(sa));
        sa.sun_family = AF_UNIX;
        if (strlen(path) >= sizeof(sa.sun_path))
                die("socket path too long");
        strcpy(sa.sun_path, path);
        if (connect(fd, (struct sockaddr *)&sa, sizeof(sa)) < 0) {
                fprintf(stderr, "service: cannot connect to serviced at %s: %s\n"
                                "(is serviced running? it is pid 1, started by the "
                                "kernel as /sbin/init)\n",
                        path, strerror(errno));
                exit(1);
        }
        return fd;
}

static void write_all(int fd, const char *s, size_t n)
{
        while (n) {
                ssize_t r = write(fd, s, n);
                if (r < 0) {
                        if (errno == EINTR)
                                continue;
                        die("write to serviced failed");
                }
                s += r;
                n -= (size_t)r;
        }
}

/* Send one request line, slurp the answer: the body as a malloc'd string
 * (NULL when empty) and the daemon's status in *rc.  Used by the FreeBSD
 * shortcuts (-e, -R, rcvar), which need a look at the reply before they
 * speak or send more requests. */
static char *request(const char *sock, const char *cmdline, int *rc)
{
        int fd = connect_ctl(sock);
        char req[MAXREQ + 2];
        size_t l = strlen(cmdline);
        if (l >= MAXREQ)
                die("command line too long");
        memcpy(req, cmdline, l);
        req[l++] = '\n';
        write_all(fd, req, l);

        char hdr[128];
        size_t hl = 0;
        for (;;) {
                char ch;
                ssize_t r = read(fd, &ch, 1);
                if (r < 0 && errno == EINTR)
                        continue;
                if (r <= 0)
                        die("serviced closed the connection without answering");
                if (ch == '\n')
                        break;
                if (hl < sizeof(hdr) - 1)
                        hdr[hl++] = ch;
        }
        hdr[hl] = 0;
        unsigned long body = 0;
        if (sscanf(hdr, "RC %d LEN %lu", rc, &body) != 2) {
                if (sscanf(hdr, "RC %d STREAM", rc) != 1)
                        die("malformed answer from serviced");
                body = (unsigned long)-1;
        }
        char *out = NULL;
        size_t have = 0;
        char buf[4096];
        while (body) {
                size_t want = sizeof(buf);
                if (body != (unsigned long)-1 && body < want)
                        want = body;
                ssize_t r = read(fd, buf, want);
                if (r < 0 && errno == EINTR)
                        continue;
                if (r <= 0)
                        break;
                char *nout = realloc(out, have + (size_t)r + 1);
                if (!nout)
                        die("out of memory");
                out = nout;
                memcpy(out + have, buf, (size_t)r);
                have += (size_t)r;
                out[have] = 0;
                if (body != (unsigned long)-1)
                        body -= (unsigned long)r;
        }
        close(fd);
        return out;
}

static bool is_known_cmd(const char *w)
{
        static const char *const cmds[] = {
                "list-units", "list-unit-files", "list-jobs", "list-dependencies",
                "status", "show", "cat", "is-active", "is-failed", "is-enabled",
                "start", "stop", "restart", "try-restart", "reload",
                "reload-or-restart", "isolate", "rescue", "default", "enable",
                "disable", "mask", "unmask", "kill", "reset-failed",
                "daemon-reload", "get-default", "set-default", "poweroff",
                "reboot", "halt", "exit", "journal", "analyze", "verify",
                "version", "ping", "help", NULL};
        for (int i = 0; cmds[i]; i++)
                if (!strcmp(w, cmds[i]))
                        return true;
        return false;
}

/* "sshd" -> "sshd.service"; "getty@tty1" -> "getty@tty1.service".  A word
 * that already ends in .service / .target, or carries a dot at all, goes
 * through untouched (patterns like ssh\* too). */
static char *unit_word(const char *w)
{
        static char buf[MAXREQ];
        if (strchr(w, '.') || strchr(w, '*') || strchr(w, '?'))
                return (char *)w;
        snprintf(buf, sizeof(buf), "%s.service", w);
        return buf;
}

int main(int argc, char **argv)
{
        const char *sock = getenv("SERVICED_SOCKET");
        if (!sock || !*sock)
                sock = DEFAULT_SOCKET;

        int color = isatty(1);
        const char *cmd = NULL;
        const char *unit_first = NULL;  /* FreeBSD order: UNIT COMMAND ... */
        char flags[MAXREQ];
        size_t flen = 0;
        flags[0] = 0;
        int nargs = 0;
        char *rest[256];
        int e_flag = 0, l_flag = 0, R_flag = 0;

        for (int i = 1; i < argc; i++) {
                const char *a = argv[i];
                if (a[0] != '-' && !cmd && !unit_first) {
                        if (is_known_cmd(a))
                                cmd = a;
                        else
                                unit_first = a;     /* FreeBSD: unit comes first */
                        continue;
                }
                if (!strcmp(a, "--help") || !strcmp(a, "-h")) { usage(stdout); return 0; }
                if (!strcmp(a, "-e")) { e_flag = 1; continue; }
                if (!strcmp(a, "-l")) { l_flag = 1; continue; }
                if (!strcmp(a, "-R")) { R_flag = 1; continue; }
                if (!strncmp(a, "--socket=", 9)) { sock = a + 9; continue; }
                if (!strcmp(a, "--no-color")) { color = 0; continue; }
                if (!strcmp(a, "--color")) { color = 1; continue; }
                if (!strcmp(a, "-a") || !strcmp(a, "--all")) { add_word(flags, &flen, "--all"); continue; }
                if (!strcmp(a, "-f") || !strcmp(a, "--follow")) { add_word(flags, &flen, "--follow"); continue; }
                if (!strcmp(a, "--no-pager") || !strcmp(a, "--full")) continue;
                /* options taking a value: -t x, --type=x, -n 5, -u unit, -p x, -s sig */
                struct { const char *shorto, *longo, *key; } vo[] = {
                        {"-t", "--type", "--type"}, {"-n", "--lines", "--lines"}, {"-u", "--unit", "--unit"},
                        {"-s", "--signal", "--signal"}, {"-p", "--property", NULL}, {"--kill-who", "--kill-who", "--kill-who"},
                        {"--mode", "--mode", "--mode"}, {"--priority", "--priority", "--priority"}, {NULL, NULL, NULL}};
                bool done = false;
                for (int k = 0; vo[k].shorto && !done; k++) {
                        const char *val = NULL;
                        size_t ll = strlen(vo[k].longo);
                        if (!strcmp(a, vo[k].shorto) || !strcmp(a, vo[k].longo)) {
                                if (i + 1 >= argc) die("option needs a value");
                                val = argv[++i];
                        } else if (!strncmp(a, vo[k].longo, ll) && a[ll] == '=') {
                                val = a + ll + 1;
                        } else if (vo[k].shorto[1] != '-' && !strncmp(a, vo[k].shorto, 2) && a[2] && a[2] != '-') {
                                val = a + 2;
                        }
                        if (!val)
                                continue;
                        const char *key = vo[k].key;
                        if (!key)       /* -p: a property for show, a priority for journal */
                                key = cmd && !strcmp(cmd, "journal") ? "--priority" : "--property";
                        char opt[MAXREQ];
                        snprintf(opt, sizeof(opt), "%s=%s", key, val);
                        add_word(flags, &flen, opt);
                        done = true;
                }
                if (done)
                        continue;
                if (a[0] == '-' && a[1] == '-') {    /* --no-block --failed --reverse --now ... pass through */
                        add_word(flags, &flen, a);
                        continue;
                }
                if (a[0] == '-' && a[1]) { fprintf(stderr, "service: unknown option %s\n", a); return 2; }
                if (nargs < 256)
                        rest[nargs++] = argv[i];
        }

        /* FreeBSD order: `service sshd restart` or plain `service sshd`. */
        if (!cmd && unit_first) {
                if (nargs == 0) {
                        rest[nargs++] = (char *)unit_first;
                        cmd = "status";
                } else {
                        cmd = rest[0];
                        memmove(rest, rest + 1, (size_t)(nargs - 1) * sizeof(char *));
                        rest[nargs - 1] = (char *)unit_first;
                }
        }
        if (e_flag + l_flag + R_flag > 1) {
                usage(stderr);
                return 2;
        }

        /* ---- the FreeBSD shortcuts, served from a look at the replies ---- */
        if (e_flag || R_flag) {
                int rc = 0;
                if (e_flag) {
                        char *body = request(sock, "list-unit-files --type=service --no-color", &rc);
                        if (!body)
                                return rc ? rc : 1;
                        for (char *line = strtok(body, "\n"); line; line = strtok(NULL, "\n")) {
                                char *sp = strrchr(line, ' ');
                                if (!sp || sp == line || strcmp(sp + 1, "enabled"))
                                        continue;       /* header, blanks, other states */
                                *sp = 0;
                                char *dot = strrchr(line, '.');
                                if (dot && !strcmp(dot, ".service"))
                                        *dot = 0;
                                printf("%s\n", line);
                        }
                        free(body);
                } else {
                        char *body = request(sock, "list-units --type=service --no-color", &rc);
                        if (!body)
                                return rc ? rc : 1;
                        for (char *line = strtok(body, "\n"); line; line = strtok(NULL, "\n")) {
                                char *f[5];
                                int nf = 0;
                                for (char *t = strtok(line, " "); t && nf < 5; t = strtok(NULL, " "))
                                        f[nf++] = t;
                                if (nf < 4 || strcmp(f[2], "active") || strcmp(f[3], "running"))
                                        continue;
                                char *u = f[0];
                                if (*u == '*')
                                        u++;
                                char *dot = strrchr(u, '.');
                                if (!dot || strcmp(dot, ".service"))
                                        continue;
                                char req[MAXREQ];
                                snprintf(req, sizeof(req), "restart --no-block --no-color %s", u);
                                printf("Restarting %s\n", u);
                                int r2 = 0;
                                free(request(sock, req, &r2));
                        }
                        free(body);
                }
                return 0;
        }
        if (l_flag)
                cmd = "list-unit-files";

        if (!cmd) {
                if (nargs == 0) {
                        usage(stderr);
                        return 2;
                }
                cmd = "list-units";
        }
        if (!strcmp(cmd, "help")) { usage(stdout); return 0; }
        if (!strcmp(cmd, "verify")) {
                char *av[260];
                int n = 0;
                av[n++] = (char *)"serviced";
                av[n++] = (char *)"--check";
                for (int i = 0; i < nargs && n < 258; i++)
                        av[n++] = unit_word(rest[i]);
                av[n] = NULL;
                execv("/usr/bin/serviced", av);
                execvp("serviced", av);
                die("cannot run serviced --check");
        }

        /* rcvar: the FreeBSD rc.conf answer for one unit. */
        if (!strcmp(cmd, "rcvar")) {
                if (nargs != 1) {
                        fprintf(stderr, "service: rcvar takes exactly one unit\n");
                        return 2;
                }
                char req[MAXREQ];
                snprintf(req, sizeof(req), "is-enabled --no-color %s", unit_word(rest[0]));
                int rc = 0;
                free(request(sock, req, &rc));
                char *u = unit_word(rest[0]);
                char *dot = strrchr(u, '.');
                if (dot && !strcmp(dot, ".service"))
                        *dot = 0;
                printf("# %s\n%s_enable=\"%s\"\n", u, u, rc == 0 ? "YES" : "NO");
                return 0;
        }

        char req[MAXREQ + 2];
        size_t len = 0;
        req[0] = 0;
        add_word(req, &len, cmd);
        if (flen) {              /* every flag was validated word by word already */
                if (len + flen + 2 >= MAXREQ)
                        die("command line too long");
                req[len++] = ' ';
                memcpy(req + len, flags, flen);
                len += flen;
                req[len] = 0;
        }
        if (color)
                add_word(req, &len, "--color");
        /* the unit-taking commands get the .service suffix for free */
        bool takes_units = !strcmp(cmd, "start") || !strcmp(cmd, "stop") ||
                !strcmp(cmd, "restart") || !strcmp(cmd, "try-restart") ||
                !strcmp(cmd, "reload") || !strcmp(cmd, "reload-or-restart") ||
                !strcmp(cmd, "status") || !strcmp(cmd, "show") || !strcmp(cmd, "cat") ||
                !strcmp(cmd, "is-active") || !strcmp(cmd, "is-failed") ||
                !strcmp(cmd, "is-enabled") || !strcmp(cmd, "enable") ||
                !strcmp(cmd, "disable") || !strcmp(cmd, "mask") || !strcmp(cmd, "unmask") ||
                !strcmp(cmd, "kill");
        for (int i = 0; i < nargs; i++)
                add_word(req, &len, takes_units ? unit_word(rest[i]) : rest[i]);
        req[len++] = '\n';

        int fd = connect_ctl(sock);
        write_all(fd, req, len);

        /* the header line */
        char hdr[128];
        size_t hl = 0;
        for (;;) {
                char ch;
                ssize_t r = read(fd, &ch, 1);
                if (r < 0 && errno == EINTR)
                        continue;
                if (r <= 0)
                        die("serviced closed the connection without answering");
                if (ch == '\n')
                        break;
                if (hl < sizeof(hdr) - 1)
                        hdr[hl++] = ch;
        }
        hdr[hl] = 0;
        int rc = 0;
        unsigned long body = 0;
        if (sscanf(hdr, "RC %d LEN %lu", &rc, &body) != 2) {
                if (sscanf(hdr, "RC %d STREAM", &rc) != 1)
                        die("malformed answer from serviced");
                body = (unsigned long)-1;
        }
        char buf[4096];
        while (body) {
                size_t want = sizeof(buf);
                if (body != (unsigned long)-1 && body < want)
                        want = body;
                ssize_t r = read(fd, buf, want);
                if (r < 0 && errno == EINTR)
                        continue;
                if (r <= 0)
                        break;
                write_all(rc ? 2 : 1, buf, (size_t)r);
                if (body != (unsigned long)-1)
                        body -= (unsigned long)r;
        }
        close(fd);
        return rc > 255 ? 255 : rc;
}
