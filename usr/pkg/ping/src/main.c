/* SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * ping -- ICMP echo, IPv4 and IPv6.
 *
 *   ping [-4 | -6] [-c count] [-i interval] [-W timeout] [-s size] [-q] <host>
 *
 * Uses an unprivileged "ping socket": socket(AF_INET, SOCK_DGRAM,
 * IPPROTO_ICMP) or its AF_INET6 / IPPROTO_ICMPV6 twin, as on Linux.  The kernel sends the ICMP message we hand it
 * (the checksum is its job) and returns the echo replies that carry our
 * identifier, without the IP header.  <host> is an address, or a name the * libc resolver can look up (/etc/hosts, then DNS).
 */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <netdb.h>
#include <netinet/in.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <time.h>
#include <unistd.h>

#define ICMP_ECHO_REQUEST 8
#define ICMP_ECHO_REPLY   0
#define ICMP6_ECHO_REQUEST 128
#define ICMP6_ECHO_REPLY   129
#ifndef IPPROTO_ICMPV6
#define IPPROTO_ICMPV6 58
#endif

static long long now_us(void)
{
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (long long)ts.tv_sec * 1000000LL + ts.tv_nsec / 1000;
}

static int resolve(const char *host, int family, struct sockaddr_storage *out, socklen_t *len)
{
    struct addrinfo hints, *res = NULL;
    int e;

    memset(&hints, 0, sizeof hints);
    hints.ai_family = family;
    hints.ai_socktype = SOCK_DGRAM;
    e = getaddrinfo(host, NULL, &hints, &res);
    if (e)
        return e;
    memcpy(out, res->ai_addr, res->ai_addrlen);
    *len = res->ai_addrlen;
    freeaddrinfo(res);
    return 0;
}

static void set_timeout(int s, long long us)
{
    struct timeval tv;
    if (us < 1000)
        us = 1000;
    tv.tv_sec = us / 1000000;
    tv.tv_usec = us % 1000000;
    setsockopt(s, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
}

int main(int argc, char **argv)
{
    int count = 4, size = 56, quiet = 0;
    long interval_ms = 1000, wait_ms = 2000;
    const char *host = NULL;
    struct sockaddr_storage dst;
    socklen_t dst_len = 0;
    int family = AF_UNSPEC, v6;
    char ip[INET6_ADDRSTRLEN];
    unsigned char out[8 + 1500], in[1500];
    unsigned short ident = (unsigned short)(getpid() & 0xFFFF);
    int s, sent = 0, got = 0;
    long long min = -1, max = 0, sum = 0;

    for (int i = 1; i < argc; i++) {
        if (strcmp(argv[i], "-c") == 0 && i + 1 < argc)
            count = atoi(argv[++i]);
        else if (strcmp(argv[i], "-i") == 0 && i + 1 < argc)
            interval_ms = (long)(atof(argv[++i]) * 1000);
        else if (strcmp(argv[i], "-W") == 0 && i + 1 < argc)
            wait_ms = (long)(atof(argv[++i]) * 1000);
        else if (strcmp(argv[i], "-s") == 0 && i + 1 < argc)
            size = atoi(argv[++i]);
        else if (strcmp(argv[i], "-q") == 0)
            quiet = 1;
        else if (strcmp(argv[i], "-4") == 0)
            family = AF_INET;
        else if (strcmp(argv[i], "-6") == 0)
            family = AF_INET6;
        else if (argv[i][0] != '-')
            host = argv[i];
        else {
            host = NULL;
            break;
        }
    }
    if (!host || count < 1 || size < 0 || size > 1400) {
        fprintf(stderr, "usage: ping [-4 | -6] [-c count] [-i interval] [-W timeout] [-s size] [-q] <host>\n");
        return 2;
    }
    {
        int e = resolve(host, family, &dst, &dst_len);
        if (e) {
            fprintf(stderr, "ping: %s: %s\n", host, gai_strerror(e));
            return 2;
        }
    }
    v6 = dst.ss_family == AF_INET6;
    if (v6)
        inet_ntop(AF_INET6, &((struct sockaddr_in6 *)&dst)->sin6_addr, ip, sizeof ip);
    else
        inet_ntop(AF_INET, &((struct sockaddr_in *)&dst)->sin_addr, ip, sizeof ip);

    s = socket(dst.ss_family, SOCK_DGRAM, v6 ? IPPROTO_ICMPV6 : IPPROTO_ICMP);
    if (s < 0) {
        perror("ping: socket");
        return 2;
    }
    printf("PING %s (%s) %d(%d) bytes of data.\n", host, ip, size, size + (v6 ? 48 : 28));

    for (int seq = 1; seq <= count; seq++) {
        long long t0, deadline;
        int replied = 0;

        memset(out, 0, 8);
        out[0] = v6 ? ICMP6_ECHO_REQUEST : ICMP_ECHO_REQUEST;
        out[4] = (unsigned char)(ident >> 8);
        out[5] = (unsigned char)ident;
        out[6] = (unsigned char)(seq >> 8);
        out[7] = (unsigned char)seq;
        for (int i = 0; i < size; i++)
            out[8 + i] = (unsigned char)('a' + i % 23);
        t0 = now_us();
        if (sendto(s, out, 8 + size, 0, (struct sockaddr *)&dst, dst_len) < 0) {
            fprintf(stderr, "ping: sendto: %s\n", strerror(errno));
        } else {
            sent++;
            deadline = t0 + wait_ms * 1000LL;
            while (!replied) {
                struct sockaddr_storage from;
                socklen_t fl = sizeof from;
                long long left = deadline - now_us();
                ssize_t n;
                if (left <= 0)
                    break;
                set_timeout(s, left);
                n = recvfrom(s, in, sizeof in, 0, (struct sockaddr *)&from, &fl);
                if (n < 0)
                    break;                                   /* timeout */
                if (n >= 8 && in[0] == (v6 ? ICMP6_ECHO_REPLY : ICMP_ECHO_REPLY) &&
                    (unsigned)((in[4] << 8) | in[5]) == ident && (unsigned)((in[6] << 8) | in[7]) == (unsigned)seq) {
                    long long rtt = now_us() - t0;
                    replied = 1;
                    got++;
                    sum += rtt;
                    if (min < 0 || rtt < min)
                        min = rtt;
                    if (rtt > max)
                        max = rtt;
                    if (!quiet)
                        printf("%d bytes from %s: icmp_seq=%d time=%lld.%03lld ms\n",
                               (int)n, ip, seq, rtt / 1000, rtt % 1000);
                }
            }
            if (!replied && !quiet)
                printf("no answer yet for icmp_seq=%d\n", seq);
        }
        if (seq < count) {
            long long rest = t0 + interval_ms * 1000LL - now_us();
            if (rest > 0)
                usleep((useconds_t)rest);
        }
    }
    close(s);
    printf("\n--- %s ping statistics ---\n", host);
    printf("%d packets transmitted, %d received, %d%% packet loss\n", sent, got,
           sent ? (sent - got) * 100 / sent : 100);
    if (got)
        printf("rtt min/avg/max = %lld.%03lld/%lld.%03lld/%lld.%03lld ms\n", min / 1000, min % 1000,
               (sum / got) / 1000, (sum / got) % 1000, max / 1000, max % 1000);
    return got ? 0 : 1;
}
