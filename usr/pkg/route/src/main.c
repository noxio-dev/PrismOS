/* SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * route -- the routing table: the connected network and the default gateway.
 *
 *   route [-n]                       show the table (/proc/route)
 *   route add default gw <addr>      set the default gateway (root only)
 *   route del default                clear it
 *
 * Only the default route can be changed (PSIOCADDRT / PSIOCDELRT, see
 * sys/kern/src/user/fd/inet.rs); there is no host or network route to add.
 */
#include <arpa/inet.h>
#include <errno.h>
#include <netinet/in.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <unistd.h>

#define PSIOCADDRT 0x890B
#define PSIOCDELRT 0x890C
#define PRTF_UP      0x0001
#define PRTF_GATEWAY 0x0002

static void addr_text(unsigned long le, char *out, size_t n)
{
    struct in_addr a;
    a.s_addr = (in_addr_t)le;         /* /proc/route is the little-endian hex of the wire bytes */
    inet_ntop(AF_INET, &a, out, n);
}

static int show(int numeric)
{
    FILE *f = fopen("/proc/route", "r");
    char line[256];

    (void)numeric;                    /* there are no names to resolve here */
    if (!f) {
        perror("route: /proc/route");
        return 1;
    }
    printf("Kernel IP routing table\n");
    printf("%-16s %-16s %-16s %-6s %s\n", "Destination", "Gateway", "Genmask", "Flags", "Iface");
    if (!fgets(line, sizeof line, f)) {           /* header */
        fclose(f);
        return 0;
    }
    while (fgets(line, sizeof line, f)) {
        char iface[16], d[32], g[32], m[32], fl[8];
        unsigned long dst, gw, mask, flags;
        int refcnt, use, metric;
        if (sscanf(line, "%15s %lx %lx %lx %d %d %d %lx", iface, &dst, &gw, &flags, &refcnt, &use, &metric, &mask) != 8)
            continue;
        addr_text(dst, d, sizeof d);
        addr_text(gw, g, sizeof g);
        addr_text(mask, m, sizeof m);
        fl[0] = '\0';
        if (flags & PRTF_UP)
            strcat(fl, "U");
        if (flags & PRTF_GATEWAY)
            strcat(fl, "G");
        printf("%-16s %-16s %-16s %-6s %s\n", dst == 0 ? "default" : d, gw == 0 ? "*" : g, m, fl, iface);
    }
    fclose(f);
    return 0;
}

static int change(int add, const char *gw_text)
{
    char rt[120];
    struct sockaddr_in *dst = (struct sockaddr_in *)(rt + 8);
    struct sockaddr_in *gw = (struct sockaddr_in *)(rt + 24);
    unsigned short flags = PRTF_UP | PRTF_GATEWAY;
    int s = socket(AF_INET, SOCK_DGRAM, 0);
    int rc;

    if (s < 0) {
        perror("route: socket");
        return 1;
    }
    memset(rt, 0, sizeof rt);
    dst->sin_family = AF_INET;                   /* 0.0.0.0: the default route */
    gw->sin_family = AF_INET;
    if (add && inet_pton(AF_INET, gw_text, &gw->sin_addr) != 1) {
        fprintf(stderr, "route: bad gateway '%s'\n", gw_text);
        close(s);
        return 1;
    }
    memcpy(rt + 56, &flags, sizeof flags);
    rc = ioctl(s, add ? PSIOCADDRT : PSIOCDELRT, rt);
    if (rc < 0)
        fprintf(stderr, "route: %s: %s\n", add ? "PSIOCADDRT" : "PSIOCDELRT", strerror(errno));
    close(s);
    return rc < 0;
}

int main(int argc, char **argv)
{
    if (argc == 1 || (argc == 2 && strcmp(argv[1], "-n") == 0))
        return show(1);
    if (argc == 5 && strcmp(argv[1], "add") == 0 && strcmp(argv[2], "default") == 0 && strcmp(argv[3], "gw") == 0)
        return change(1, argv[4]);
    if (argc == 3 && strcmp(argv[1], "del") == 0 && strcmp(argv[2], "default") == 0)
        return change(0, NULL);
    fprintf(stderr, "usage: route [-n]\n       route add default gw <addr>\n       route del default\n");
    return 1;
}
