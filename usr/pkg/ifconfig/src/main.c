/* SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * ifconfig -- show and set the network interfaces.
 *
 *   ifconfig [-a]                    every interface
 *   ifconfig <if>                    one interface
 *   ifconfig <if> <addr> [netmask <mask>] [up]
 *                                    set the address (root only; "up" is
 *                                    accepted, the interface is always up)
 *
 * It talks to the kernel with the Linux ioctls on a datagram socket:
 * PSIOCGIFCONF lists the interfaces, PSIOCGIFADDR / NETMASK / BRDADDR / FLAGS /
 * HWADDR / MTU read one, PSIOCSIFADDR / PSIOCSIFNETMASK write it
 * (sys/kern/src/user/fd/inet.rs).  The structures are spelled out here, so
 * the program does not depend on which headers a libc ships.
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

#define PSIOCGIFCONF    0x8912
#define PSIOCGIFFLAGS   0x8913
#define PSIOCSIFFLAGS   0x8914
#define PSIOCGIFADDR    0x8915
#define PSIOCSIFADDR    0x8916
#define PSIOCGIFBRDADDR 0x8919
#define PSIOCGIFNETMASK 0x891B
#define PSIOCSIFNETMASK 0x891C
#define PSIOCGIFMTU     0x8921
#define PSIOCGIFHWADDR  0x8927

#define PIFF_UP        0x1
#define PIFF_BROADCAST 0x2
#define PIFF_LOOPBACK  0x8
#define PIFF_RUNNING   0x40
#define PIFF_MULTICAST 0x1000

struct pifreq {                 /* struct ifreq: 40 bytes */
    char name[16];
    union {
        struct sockaddr_in addr;
        struct sockaddr hw;
        short flags;
        int ivalue;
        char pad[24];
    } u;
};

struct pifconf {                /* struct ifconf */
    int len;
    char *buf;
};

static int sk = -1;

static int query(unsigned long req, const char *name, struct pifreq *r)
{
    memset(r, 0, sizeof *r);
    strncpy(r->name, name, sizeof r->name - 1);
    return ioctl(sk, req, r);
}

static const char *ip_str(const struct sockaddr_in *a, char *buf, size_t n)
{
    return inet_ntop(AF_INET, &a->sin_addr, buf, n);
}

/* The IPv6 addresses, from /proc/if_inet6 (the ioctls only know IPv4). */
static void show_inet6(const char *name)
{
    FILE *f = fopen("/proc/if_inet6", "r");
    char line[128], h[40], dev[16], text[INET6_ADDRSTRLEN];
    unsigned idx, plen, scope, fl, v;
    unsigned char a[16];

    if (!f)
        return;
    while (fgets(line, sizeof line, f)) {
        if (sscanf(line, "%32s %x %x %x %x %15s", h, &idx, &plen, &scope, &fl, dev) != 6 || strcmp(dev, name))
            continue;
        for (int i = 0; i < 16; i++) {
            v = 0;
            sscanf(h + 2 * i, "%2x", &v);
            a[i] = (unsigned char)v;
        }
        printf("        inet6 %s  prefixlen %u%s\n", inet_ntop(AF_INET6, a, text, sizeof text), plen,
               fl & 0x40 ? "  tentative" : "");
    }
    fclose(f);
}

static void show(const char *name)
{
    struct pifreq r;
    char a[32];
    unsigned short flags = 0;
    int mtu = 0;

    if (query(PSIOCGIFFLAGS, name, &r) < 0) {
        fprintf(stderr, "ifconfig: %s: %s\n", name, strerror(errno));
        return;
    }
    flags = (unsigned short)r.u.flags;
    if (query(PSIOCGIFMTU, name, &r) == 0)
        mtu = r.u.ivalue;

    printf("%s: flags=%u<", name, flags);
    {
        const char *sep = "";
        static const struct { unsigned bit; const char *n; } f[] = {
            { PIFF_UP, "UP" }, { PIFF_BROADCAST, "BROADCAST" }, { PIFF_LOOPBACK, "LOOPBACK" },
            { PIFF_RUNNING, "RUNNING" }, { PIFF_MULTICAST, "MULTICAST" },
        };
        for (unsigned i = 0; i < sizeof f / sizeof f[0]; i++)
            if (flags & f[i].bit) {
                printf("%s%s", sep, f[i].n);
                sep = ",";
            }
    }
    printf(">  mtu %d\n", mtu);

    if (query(PSIOCGIFADDR, name, &r) == 0) {
        printf("        inet %s", ip_str(&r.u.addr, a, sizeof a));
        if (query(PSIOCGIFNETMASK, name, &r) == 0)
            printf("  netmask %s", ip_str(&r.u.addr, a, sizeof a));
        if (!(flags & PIFF_LOOPBACK) && query(PSIOCGIFBRDADDR, name, &r) == 0)
            printf("  broadcast %s", ip_str(&r.u.addr, a, sizeof a));
        printf("\n");
    }
    show_inet6(name);
    if (query(PSIOCGIFHWADDR, name, &r) == 0 && !(flags & PIFF_LOOPBACK)) {
        const unsigned char *m = (const unsigned char *)r.u.hw.sa_data;
        printf("        ether %02x:%02x:%02x:%02x:%02x:%02x  (Ethernet)\n",
               m[0], m[1], m[2], m[3], m[4], m[5]);
    } else if (flags & PIFF_LOOPBACK) {
        printf("        loop  (Local Loopback)\n");
    }
    printf("\n");
}

static int set_addr(const char *name, unsigned long req, const char *text)
{
    struct pifreq r;
    memset(&r, 0, sizeof r);
    strncpy(r.name, name, sizeof r.name - 1);
    r.u.addr.sin_family = AF_INET;
    if (inet_pton(AF_INET, text, &r.u.addr.sin_addr) != 1) {
        fprintf(stderr, "ifconfig: bad address '%s'\n", text);
        return 1;
    }
    if (ioctl(sk, req, &r) < 0) {
        fprintf(stderr, "ifconfig: %s: %s\n", name, strerror(errno));
        return 1;
    }
    return 0;
}

static int list_all(void)
{
    char buf[40 * 16];
    struct pifconf c = { sizeof buf, buf };
    if (ioctl(sk, PSIOCGIFCONF, &c) < 0) {
        fprintf(stderr, "ifconfig: PSIOCGIFCONF: %s\n", strerror(errno));
        return 1;
    }
    for (int i = 0; i + 40 <= c.len; i += 40) {
        char name[17];
        memcpy(name, buf + i, 16);
        name[16] = '\0';
        show(name);
    }
    return 0;
}

int main(int argc, char **argv)
{
    int rc = 0;

    sk = socket(AF_INET, SOCK_DGRAM, 0);
    if (sk < 0) {
        perror("ifconfig: socket");
        return 1;
    }
    if (argc > 1 && strcmp(argv[1], "-a") == 0) {
        argc--;
        argv++;
    }
    if (argc == 1)
        rc = list_all();
    else if (argc == 2)
        show(argv[1]);
    else {
        const char *name = argv[1];
        int i = 2;
        if (strcmp(argv[i], "up") != 0 && strcmp(argv[i], "down") != 0 && strcmp(argv[i], "netmask") != 0) {
            rc |= set_addr(name, PSIOCSIFADDR, argv[i]);
            i++;
        }
        while (i < argc) {
            if (strcmp(argv[i], "netmask") == 0 && i + 1 < argc) {
                rc |= set_addr(name, PSIOCSIFNETMASK, argv[i + 1]);
                i += 2;
            } else if (strcmp(argv[i], "up") == 0 || strcmp(argv[i], "down") == 0) {
                i++;
            } else {
                fprintf(stderr, "usage: ifconfig [-a] [<if> [<addr>] [netmask <mask>] [up]]\n");
                rc = 1;
                break;
            }
        }
        if (rc == 0)
            show(name);
    }
    close(sk);
    return rc;
}
