/* SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * init -- pid 1, the launcher of serviced (the PrismOS service manager).
 *
 * The kernel starts /sbin/init (the usr-merge symlink to /usr/bin/init,
 * this package) as pid 1 (sys/kern/src/main.rs).  Everything a boot owes
 * now lives in serviced: the pseudo file system mounts, the unit files,
 * the dependency-ordered start-up that replaces /etc/rc, the gettys, the
 * supervision and the shutdown protocol.  This program only hands the
 * crown over: it execs /usr/bin/serviced, which keeps pid 1 (execve
 * replaces the image, the pid stays) and detects its own role through
 * getpid() == 1.  A missing or failing serviced falls back to the
 * kernel's rescue shell, like any init that dies
 * (`kernel_options="init=kshell"` forces it).
 *
 * Deliberately tiny: one exec, nothing else.  The service manager is the
 * init; this file is just its /sbin/init spelling.
 */

#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

#define SERVICED "/usr/bin/serviced"

int main(int argc, char **argv)
{
        (void)argc;
        char *av[] = {argv[0], NULL};
        execv(SERVICED, av);

        /* Only reached when serviced is missing or not executable: the
         * kernel drops to the rescue shell when pid 1 returns. */
        fprintf(stderr, "init: cannot exec %s (%s) -- falling back to the "
                        "rescue shell (kernel_options=\"init=kshell\")\n",
                SERVICED, strerror(errno));
        return 1;
}
