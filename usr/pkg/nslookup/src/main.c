/* SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * nslookup -- look up the IPv4 and IPv6 addresses of a name with a DNS query over UDP.
 *
 *   nslookup <name> [server]
 *
 * It does not go through the libc resolver: it builds the query itself
 * (types A and AAAA, recursion desired) and reads the first nameserver of
 * /etc/resolv.conf unless one is given, so it tests the UDP path on its own
 * and tells a DNS problem from a libc one.
 */
#include <arpa/inet.h>
#include <errno.h>
#include <netinet/in.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <unistd.h>

static int default_server(char *out, size_t n)
{
    FILE *f = fopen("/etc/resolv.conf", "r");
    char line[128], addr[64];

    if (f) {
        while (fgets(line, sizeof line, f)) {
            if (sscanf(line, "nameserver %63s", addr) == 1) {
                fclose(f);
                snprintf(out, n, "%s", addr);
                return 0;
            }
        }
        fclose(f);
    }
    snprintf(out, n, "10.0.2.3");                 /* QEMU's user-mode resolver */
    return 0;
}

/* Build the query; returns its length, or -1 when the name does not fit. */
static int build_query(unsigned char *q, size_t cap, const char *name, unsigned short id, int type)
{
    size_t o = 12;
    const char *p = name;

    memset(q, 0, 12);
    q[0] = (unsigned char)(id >> 8);
    q[1] = (unsigned char)id;
    q[2] = 0x01;                                   /* RD */
    q[5] = 1;                                      /* one question */
    while (*p) {
        const char *dot = strchr(p, '.');
        size_t len = dot ? (size_t)(dot - p) : strlen(p);
        if (len == 0 || len > 63 || o + len + 6 > cap)
            return -1;
        q[o++] = (unsigned char)len;
        memcpy(q + o, p, len);
        o += len;
        p += len;
        if (*p == '.')
            p++;
    }
    q[o++] = 0;
    q[o++] = 0; q[o++] = (unsigned char)type;      /* QTYPE */
    q[o++] = 0; q[o++] = 1;                        /* QCLASS IN */
    return (int)o;
}

/* Skip a (possibly compressed) name; returns the offset after it, or -1. */
static int skip_name(const unsigned char *m, int len, int o)
{
    while (o < len) {
        if (m[o] == 0)
            return o + 1;
        if ((m[o] & 0xC0) == 0xC0)
            return o + 2 <= len ? o + 2 : -1;
        o += m[o] + 1;
    }
    return -1;
}

/* Ask for one record type and print what comes back: the number of
 * addresses, or -1 when there is no usable answer (already reported). */
static int lookup(int s, const char *name, int qtype)
{
    unsigned char q[512], r[1500];
    unsigned short id = (unsigned short)((getpid() + qtype) * 2654435761u >> 8);
    int ql = build_query(q, sizeof q, name, id, qtype), n = -1;
    int rcode, qd, an, o = 12, found = 0;

    if (ql < 0) {
        fprintf(stderr, "nslookup: bad name '%s'\n", name);
        return -1;
    }
    for (int attempt = 0; attempt < 3 && n < 0; attempt++) {
        if (send(s, q, ql, 0) < 0) {
            fprintf(stderr, "nslookup: send: %s\n", strerror(errno));
            return -1;
        }
        n = (int)recv(s, r, sizeof r, 0);
        if (n >= 12 && (unsigned)((r[0] << 8) | r[1]) != id)
            n = -1;                                /* somebody else's answer */
    }
    if (n < 12) {
        fprintf(stderr, ";; connection timed out; no servers could be reached\n");
        return -1;
    }
    rcode = r[3] & 0x0F;
    qd = (r[4] << 8) | r[5];
    an = (r[6] << 8) | r[7];
    if (rcode == 3) {
        printf("** server can't find %s: NXDOMAIN\n", name);
        return -1;
    }
    if (rcode != 0) {
        printf("** server answered with error code %d\n", rcode);
        return -1;
    }
    for (int i = 0; i < qd; i++) {
        o = skip_name(r, n, o);
        if (o < 0 || o + 4 > n)
            goto bad;
        o += 4;
    }
    for (int i = 0; i < an; i++) {
        int type, rdlen;
        o = skip_name(r, n, o);
        if (o < 0 || o + 10 > n)
            goto bad;
        type = (r[o] << 8) | r[o + 1];
        rdlen = (r[o + 8] << 8) | r[o + 9];
        o += 10;
        if (o + rdlen > n)
            goto bad;
        if (type == qtype && rdlen == (type == 1 ? 4 : 16)) {
            char a[INET6_ADDRSTRLEN];
            inet_ntop(type == 1 ? AF_INET : AF_INET6, r + o, a, sizeof a);
            printf("Name:    %s\nAddress: %s\n", name, a);
            found++;
        }
        o += rdlen;
    }
    return found;
bad:
    fprintf(stderr, "nslookup: malformed answer\n");
    return -1;
}

int main(int argc, char **argv)
{
    char server[64];
    struct sockaddr_storage ss;
    struct sockaddr_in *sa = (struct sockaddr_in *)&ss;
    struct sockaddr_in6 *sa6 = (struct sockaddr_in6 *)&ss;
    struct timeval tv = { 3, 0 };
    socklen_t len = sizeof *sa;
    int s, a, aaaa;

    if (argc < 2 || argc > 3) {
        fprintf(stderr, "usage: nslookup <name> [server]\n");
        return 2;
    }
    if (argc == 3)
        snprintf(server, sizeof server, "%s", argv[2]);
    else
        default_server(server, sizeof server);
    memset(&ss, 0, sizeof ss);
    if (inet_pton(AF_INET, server, &sa->sin_addr) == 1) {
        sa->sin_family = AF_INET;
        sa->sin_port = htons(53);
    } else if (inet_pton(AF_INET6, server, &sa6->sin6_addr) == 1) {
        sa6->sin6_family = AF_INET6;
        sa6->sin6_port = htons(53);
        len = sizeof *sa6;
    } else {
        fprintf(stderr, "nslookup: bad server address '%s'\n", server);
        return 2;
    }
    s = socket(ss.ss_family, SOCK_DGRAM, 0);
    if (s < 0) {
        perror("nslookup: socket");
        return 2;
    }
    setsockopt(s, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
    if (connect(s, (struct sockaddr *)&ss, len) < 0) {
        fprintf(stderr, "nslookup: %s: %s\n", server, strerror(errno));
        return 2;
    }
    printf("Server:  %s\nAddress: %s#53\n\n", server, server);
    a = lookup(s, argv[1], 1);
    aaaa = a < 0 ? -1 : lookup(s, argv[1], 28);
    close(s);
    if (a < 0)
        return 1;
    if (a == 0 && aaaa <= 0) {
        printf("** no address for %s\n", argv[1]);
        return 1;
    }
    return 0;
}
