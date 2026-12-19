/* SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * main.c -- serviced's entry point.
 *
 * As pid 1 (the kernel starts /sbin/init, this package: /usr/bin/init
 * execs serviced) it mounts the pseudo file
 * systems, loads the unit files and brings up default.target.  Anywhere else
 * it is a private service manager over --unit-dir / --runtime-dir, which is
 * also how the host test-suite runs it.
 */
#include "serviced.h"

#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <signal.h>
#include <unistd.h>

static void usage(FILE *f)
{
        fprintf(f,
                "usage: serviced [options]\n"
                "  --unit-dir=DIR      unit search path, repeatable; the first is where enable writes\n"
                "  --runtime-dir=DIR   control socket and state (default /run/serviced)\n"
                "  --conf=FILE         manager settings (default /etc/serviced/serviced.conf)\n"
                "  --user              run as an ordinary supervisor even if pid 1\n"
                "  --show-status       print [  OK  ] lines on stdout\n"
                "  --debug             verbose log on stderr\n"
                "  --no-start          load the units but do not start default.target\n"
                "  --check FILE...     lint unit files and exit\n"
                "  --version\n");
}

int main(int argc, char **argv)
{
        manager_t *m = manager_new();
        bool user = false, check = false;
        strv_t files = {0};
        m->is_pid1 = getpid() == 1;

        for (int i = 1; i < argc; i++) {
                const char *a = argv[i];
                if (check && a[0] != '-') strv_pushd(&files, a);
                else if (!strncmp(a, "--unit-dir=", 11)) strv_pushd(&m->unit_dirs, a + 11);
                else if (!strncmp(a, "--runtime-dir=", 14)) { free(m->runtime_dir); m->runtime_dir = xstrdup(a + 14); }
                else if (!strncmp(a, "--conf=", 7)) { free(m->conf_path); m->conf_path = xstrdup(a + 7); }
                else if (!strcmp(a, "--user")) user = true;
                else if (!strcmp(a, "--show-status")) m->show_status = true;
                else if (!strcmp(a, "--debug")) m->debug = true;
                else if (!strcmp(a, "--check")) check = true;
                else if (!strcmp(a, "--no-start")) m->no_start = true;
                else if (!strcmp(a, "--version")) { printf("serviced %s\n", SERVICED_VERSION); return 0; }
                else if (!strcmp(a, "--help")) { usage(stdout); return 0; }
                else if (m->is_pid1) { /* the kernel may pass its own words: ignore them */ }
                else { fprintf(stderr, "serviced: unknown option %s\n", a); usage(stderr); return 2; }
        }
        if (user)
                m->is_pid1 = false;
        if (m->is_pid1)
                m->show_status = true;

        if (check) {
                if (!files.n) {
                        usage(stderr);
                        return 2;
                }
                m->check_mode = true;
                m->console_log = false;
                int bad = 0;
                for (size_t i = 0; i < files.n; i++) {
                        int p = unit_check_file(m, files.v[i]);
                        if (p) bad++;
                        else printf("%s: OK\n", files.v[i]);
                }
                return bad ? 1 : 0;
        }

        if (manager_setup(m) < 0)
                return 1;
        int rc = manager_run(m);
        ctl_close(m);
        if (m->is_pid1) {
                /* pid 1 must never return: the kernel would panic.  Only a failed
                 * reboot(2) gets here; keep reaping orphans and wait. */
                fprintf(stderr, "serviced: shutdown finished but the machine is still up\n");
                for (;;)
                        pause();
        }
        journal_close(m);
        return rc;
}
