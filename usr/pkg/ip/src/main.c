/* SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * ip -- show the network configuration, in the format of iproute2.
 *
 *   ip [-4 | -6] addr | link | route | neigh  [show]
 *
 * Objects may be shortened (ip a, ip r ...).  Read-only: `ifconfig` and
 * `route` change the IPv4 settings, IPv6 configures itself.  Without netlink
 * in the kernel, everything comes from the interface ioctls and from
 * /proc/route, /proc/if_inet6, /proc/ipv6_route and /proc/neigh.
 */
#include <arpa/inet.h>
#include <netinet/in.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <unistd.h>

#define PSIOCGIFFLAGS   0x8913
#define PSIOCGIFADDR    0x8915
#define PSIOCGIFBRDADDR 0x8919
#define PSIOCGIFNETMASK 0x891B
#define PSIOCGIFMTU     0x8921
#define PSIOCGIFHWADDR  0x8927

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

static const char *const ifaces[] = { "lo", "net0" };
static int sk = -1, want4 = 1, want6 = 1;

static int query(unsigned long req, const char *name, struct pifreq *r)
{
    memset(r, 0, sizeof *r);
    strncpy(r->name, name, sizeof r->name - 1);
    return ioctl(sk, req, r);
}

static int mask_bits(unsigned long m)       /* host order */
{
    int n = 0;
    for (; m & 0x80000000ul; m = (m << 1) & 0xFFFFFFFFul)
        n++;
    return n;
}

/* 32 hex digits to text. */
static const char *hex6(const char *h, char *out, size_t n)
{
    unsigned char a[16];
    for (int i = 0; i < 16; i++) {
        unsigned v = 0;
        sscanf(h + 2 * i, "%2x", &v);
        a[i] = (unsigned char)v;
    }
    return inet_ntop(AF_INET6, a, out, n);
}

static void show_addr6(const char *name)
{
    FILE *f = fopen("/proc/if_inet6", "r");
    char line[128], h[40], dev[16], a[INET6_ADDRSTRLEN];
    unsigned idx, plen, scope, flags;

    if (!f)
        return;
    while (fgets(line, sizeof line, f)) {
        if (sscanf(line, "%32s %x %x %x %x %15s", h, &idx, &plen, &scope, &flags, dev) != 6 || strcmp(dev, name))
            continue;
        printf("    inet6 %s/%u scope %s%s%s\n", hex6(h, a, sizeof a), plen,
               scope == 0x10 ? "host" : scope == 0x20 ? "link" : scope == 0x40 ? "site" : "global",
               flags & 0x40 ? " tentative" : "", flags & 0x20 ? " deprecated" : "");
    }
    fclose(f);
}

static int show_links(int addrs)
{
    struct pifreq r;
    char a[32];

    for (unsigned i = 0; i < sizeof ifaces / sizeof ifaces[0]; i++) {
        const char *name = ifaces[i], *sep = "";
        static const struct { unsigned bit; const char *n; } fl[] = {
            { 0x8, "LOOPBACK" }, { 0x2, "BROADCAST" }, { 0x1000, "MULTICAST" }, { 0x1, "UP" }, { 0x40, "LOWER_UP" },
        };
        unsigned flags;

        if (query(PSIOCGIFFLAGS, name, &r) < 0)
            continue;                           /* no network card */
        flags = (unsigned short)r.u.flags;
        printf("%u: %s: <", i + 1, name);
        for (unsigned k = 0; k < sizeof fl / sizeof fl[0]; k++)
            if (flags & fl[k].bit) {
                printf("%s%s", sep, fl[k].n);
                sep = ",";
            }
        printf("> mtu %d\n", query(PSIOCGIFMTU, name, &r) == 0 ? r.u.ivalue : 0);
        if (query(PSIOCGIFHWADDR, name, &r) == 0) {
            const unsigned char *m = (const unsigned char *)r.u.hw.sa_data;
            printf("    link/%s %02x:%02x:%02x:%02x:%02x:%02x\n", flags & 0x8 ? "loopback" : "ether",
                   m[0], m[1], m[2], m[3], m[4], m[5]);
        }
        if (!addrs)
            continue;
        if (want4 && query(PSIOCGIFADDR, name, &r) == 0) {
            printf("    inet %s", inet_ntop(AF_INET, &r.u.addr.sin_addr, a, sizeof a));
            if (query(PSIOCGIFNETMASK, name, &r) == 0)
                printf("/%d", mask_bits(ntohl(r.u.addr.sin_addr.s_addr)));
            if (!(flags & 0x8) && query(PSIOCGIFBRDADDR, name, &r) == 0)
                printf(" brd %s", inet_ntop(AF_INET, &r.u.addr.sin_addr, a, sizeof a));
            printf(" scope %s\n", flags & 0x8 ? "host" : "global");
        }
        if (want6)
            show_addr6(name);
    }
    return 0;
}

static int show_routes(void)
{
    char line[256], dev[16], a[INET6_ADDRSTRLEN], b[INET6_ADDRSTRLEN];
    FILE *f;

    if (want4 && (f = fopen("/proc/route", "r"))) {
        unsigned long dst, gw, mask;
        unsigned flags;
        while (fgets(line, sizeof line, f)) {
            /* The addresses are the hex of the network-order word. */
            if (sscanf(line, "%15s %lx %lx %x %*s %*s %*s %lx", dev, &dst, &gw, &flags, &mask) != 5 || !strcmp(dev, "lo"))
                continue;
            struct in_addr d = { (in_addr_t)dst }, g = { (in_addr_t)gw };
            if (mask == 0)
                printf("default");
            else
                printf("%s/%d", inet_ntop(AF_INET, &d, a, sizeof a), mask_bits(ntohl((in_addr_t)mask)));
            if (flags & 2)
                printf(" via %s", inet_ntop(AF_INET, &g, b, sizeof b));
            printf(" dev %s\n", dev);
        }
        fclose(f);
    }
    /* Like iproute2, IPv6 routes only on request. */
    if (!want4 && (f = fopen("/proc/ipv6_route", "r"))) {
        char d[40], via[40];
        unsigned plen, flags;
        while (fgets(line, sizeof line, f)) {
            if (sscanf(line, "%32s %x %*s %*s %32s %*s %*s %*s %x %15s", d, &plen, via, &flags, dev) != 5 || !strcmp(dev, "lo"))
                continue;
            if (plen == 0)
                printf("default");
            else
                printf("%s/%u", hex6(d, a, sizeof a), plen);
            if (flags & 2)
                printf(" via %s", hex6(via, b, sizeof b));
            printf(" dev %s\n", dev);
        }
        fclose(f);
    }
    return 0;
}

static int show_neigh(void)
{
    char line[128], a[64], mac[32];
    FILE *f = fopen("/proc/neigh", "r");

    if (!f) {
        perror("ip: /proc/neigh");
        return 1;
    }
    while (fgets(line, sizeof line, f))
        if (sscanf(line, "%63s %31s", a, mac) == 2 && (strchr(a, ':') ? want6 : want4))
            printf("%s dev net0 lladdr %s\n", a, mac);
    fclose(f);
    return 0;
}

static int is(const char *arg, const char *word)
{
    return *arg && strncmp(arg, word, strlen(arg)) == 0;
}

int main(int argc, char **argv)
{
    int i = 1, rc = 2;

    for (; i < argc && argv[i][0] == '-'; i++) {
        if (!strcmp(argv[i], "-4"))
            want6 = 0;
        else if (!strcmp(argv[i], "-6"))
            want4 = 0;
        else
            break;
    }
    if (i < argc && (i + 1 == argc || (i + 2 == argc && (is(argv[i + 1], "show") || is(argv[i + 1], "list"))))) {
        sk = socket(AF_INET, SOCK_DGRAM, 0);
        if (sk < 0) {
            perror("ip: socket");
            return 1;
        }
        if (is(argv[i], "address"))
            rc = show_links(1);
        else if (is(argv[i], "link"))
            rc = show_links(0);
        else if (is(argv[i], "route"))
            rc = show_routes();
        else if (is(argv[i], "neighbour") || is(argv[i], "neighbor"))
            rc = show_neigh();
        close(sk);
    }
    if (rc == 2)
        fprintf(stderr, "usage: ip [-4 | -6] { addr | link | route | neigh } [show]\n"
                        "(to change the IPv4 settings: ifconfig, route)\n");
    return rc;
}
