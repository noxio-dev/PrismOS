/* SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * /usr/bin/inetsock -- AF_INET sockets, end to end (syscalls 90..102,
 * sys/kern/src/user/fd/inet.rs).  Everything runs over the loopback
 * interface (127.0.0.1), so it needs no NIC.  One line per scenario and a
 * summary ("inetsock: all 10 passed") for `make test`.  The protocol
 * machines under it are host-tested (tests/net_host.rs); this checks the
 * part that needs a kernel: descriptors, blocking, fork, poll, errno.
 *
 *   udp       bind / sendto / recvfrom with source addresses, an
 *             auto-bound sender, connected UDP, MSG_TRUNC
 *   tcp       listen / connect / accept, names, both directions, a short
 *             read keeps the rest, SHUT_WR -> EOF but the reverse still
 *             flows, close -> EOF
 *   bulk      a forked server verifies 512 KiB sent through the window
 *   refused   connect to a closed port -> ECONNREFUSED
 *   nonblock  EAGAIN on accept / recv, EINPROGRESS + POLLOUT + SO_ERROR on
 *             connect, EISCONN, POLLIN follows the data, POLLHUP a close
 *   icmp      an echo to 127.0.0.1 over a ping socket
 *   ifconf    SIOCGIFCONF / SIOCGIFADDR / SIOCGIFFLAGS for lo
 *   opts      SO_TYPE, SO_ERROR, boolean options, SO_RCVTIMEO, FIONREAD
 *   ip6       over ::1: TCP, UDP with MSG_PEEK, a ping socket; an IPv4 client
 *             on a dual-stack listener (mapped address), IPV6_V6ONLY
 *   errors    SOCK_RAW, EADDRINUSE, EISCONN, EADDRNOTAVAIL,
 *             EDESTADDRREQ, ENOTCONN
 *
 * `inetsock net` runs one more scenario that needs the NIC: an echo to
 * QEMU's gateway (10.0.2.2) over net0.
 */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <stdarg.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define PSIOCGIFCONF  0x8912
#define PSIOCGIFFLAGS 0x8913
#define PSIOCGIFADDR  0x8915
#define PIFF_UP       0x1
#define PIFF_LOOPBACK 0x8

static int fails;

static void check(const char *what, int ok, const char *detail)
{
        printf("  %-9s %s -- %s\n", what, ok ? "ok" : "FAIL", detail);
        if (!ok)
                fails++;
}

static void fmt(char *out, size_t size, const char *f, ...)
{
        va_list ap;

        va_start(ap, f);
        vsnprintf(out, size, f, ap);
        va_end(ap);
}

static long ec(long r)
{
        return r >= 0 ? r : -errno;
}

static long expect(long got, long want)
{
        return got == want;
}

static long now_ms(void)
{
        struct timespec ts;

        clock_gettime(CLOCK_MONOTONIC, &ts);
        return ts.tv_sec * 1000L + ts.tv_nsec / 1000000L;
}

static struct sockaddr_in lo(unsigned short port)
{
        struct sockaddr_in a;

        memset(&a, 0, sizeof a);
        a.sin_family = AF_INET;
        a.sin_port = htons(port);
        a.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
        return a;
}

/* The port a socket is bound to (0 on failure). */
static unsigned short port_of(int s)
{
        struct sockaddr_in a;
        socklen_t l = sizeof a;

        if (getsockname(s, (struct sockaddr *)&a, &l) < 0)
                return 0;
        return ntohs(a.sin_port);
}

/* A bound UDP socket on 127.0.0.1, port chosen by the kernel. */
static int udp_on_lo(void)
{
        struct sockaddr_in a = lo(0);
        int s = socket(AF_INET, SOCK_DGRAM, 0);

        if (s < 0 || bind(s, (struct sockaddr *)&a, sizeof a) < 0)
                return -1;
        return s;
}

/* A listening TCP socket on 127.0.0.1, port chosen by the kernel. */
static int listener(void)
{
        struct sockaddr_in a = lo(0);
        int s = socket(AF_INET, SOCK_STREAM, 0);

        if (s < 0 || bind(s, (struct sockaddr *)&a, sizeof a) < 0 || listen(s, 4) < 0)
                return -1;
        return s;
}

/* A connected pair over loopback: *c is the client, the return value the
 * accepted end; *l is left listening. */
static int tcp_pair(int *c, int *l)
{
        struct sockaddr_in a;

        *l = listener();
        if (*l < 0)
                return -1;
        a = lo(port_of(*l));
        *c = socket(AF_INET, SOCK_STREAM, 0);
        if (*c < 0 || connect(*c, (struct sockaddr *)&a, sizeof a) < 0)
                return -1;
        return accept(*l, NULL, NULL);
}

/* ---- udp ---------------------------------------------------------------- */

static int sc_udp(void)
{
        int a = udp_on_lo(), b = socket(AF_INET, SOCK_DGRAM, 0);
        struct sockaddr_in to, from;
        socklen_t fl = sizeof from;
        char buf[32], d[96];
        int bad = 0;

        if (a < 0 || b < 0) {
                check("udp", 0, "socket / bind failed");
                return 1;
        }
        to = lo(port_of(a));
        bad += sendto(b, "hello", 5, 0, (struct sockaddr *)&to, sizeof to) != 5;
        bad += recvfrom(a, buf, sizeof buf, 0, (struct sockaddr *)&from, &fl) != 5 || memcmp(buf, "hello", 5);
        bad += from.sin_addr.s_addr != htonl(INADDR_LOOPBACK);
        bad += ntohs(from.sin_port) != port_of(b) || port_of(b) == 0; /* auto-bound by the send */
        bad += sendto(a, "world", 5, 0, (struct sockaddr *)&from, fl) != 5;
        bad += recv(b, buf, sizeof buf, 0) != 5 || memcmp(buf, "world", 5);
        /* connected UDP: send / recv without addresses */
        bad += connect(b, (struct sockaddr *)&to, sizeof to) != 0;
        bad += send(b, "x", 1, 0) != 1;
        bad += recv(a, buf, sizeof buf, 0) != 1;
        /* a datagram bigger than the buffer is cut and flagged */
        {
                struct msghdr m;
                struct iovec iov = { buf, 4 };

                bad += send(b, "0123456789", 10, 0) != 10;
                memset(&m, 0, sizeof m);
                m.msg_iov = &iov;
                m.msg_iovlen = 1;
                bad += recvmsg(a, &m, 0) != 4 || !(m.msg_flags & MSG_TRUNC);
        }
        close(a);
        close(b);
        fmt(d, sizeof d, "%d failed: round trip, source address, auto-bind, connected, MSG_TRUNC", bad);
        check("udp", bad == 0, d);
        return bad;
}

/* ---- tcp ---------------------------------------------------------------- */

static int sc_tcp(void)
{
        int c = -1, l = -1, s = tcp_pair(&c, &l);
        struct sockaddr_in pa;
        socklen_t pl = sizeof pa;
        char b[16], d[96];
        int bad = 0;

        if (s < 0) {
                check("tcp", 0, "connect / accept failed");
                return 1;
        }
        bad += getpeername(s, (struct sockaddr *)&pa, &pl) != 0 || ntohs(pa.sin_port) != port_of(c);
        bad += write(c, "ping", 4) != 4;
        bad += read(s, b, sizeof b) != 4 || memcmp(b, "ping", 4);
        bad += write(s, "pong!", 5) != 5;
        usleep(20000);
        bad += read(c, b, 2) != 2 || memcmp(b, "po", 2); /* a short read keeps the rest */
        bad += read(c, b, sizeof b) != 3 || memcmp(b, "ng!", 3);
        bad += shutdown(c, SHUT_WR) != 0;
        bad += read(s, b, sizeof b) != 0; /* EOF at the peer */
        bad += write(s, "bye", 3) != 3; /* the reverse direction still flows */
        bad += read(c, b, sizeof b) != 3 || memcmp(b, "bye", 3);
        close(s);
        bad += read(c, b, sizeof b) != 0; /* EOF once the peer closed */
        close(c);
        close(l);
        fmt(d, sizeof d, "%d failed: names, both ways, short read, half close, EOF", bad);
        check("tcp", bad == 0, d);
        return bad;
}

/* ---- bulk --------------------------------------------------------------- */

#define BULK (512 * 1024)

static unsigned char pat(long i)
{
        return (unsigned char)(i * 7 + 3);
}

static int sc_bulk(void)
{
        int l = listener(), c, bad = 0, status = 0;
        struct sockaddr_in a;
        pid_t kid;
        char d[96];
        long t0, t1;

        if (l < 0) {
                check("bulk", 0, "listen failed");
                return 1;
        }
        a = lo(port_of(l));
        kid = fork();
        if (kid == 0) {
                /* the server: read everything, verify the pattern, answer with the count */
                unsigned char buf[4096];
                long total = 0;
                int s = accept(l, NULL, NULL), good = 1;
                unsigned int out;
                ssize_t n;

                if (s < 0)
                        _exit(2);
                while ((n = read(s, buf, sizeof buf)) > 0) {
                        for (ssize_t i = 0; i < n; i++)
                                if (buf[i] != pat(total + i))
                                        good = 0;
                        total += n;
                }
                out = (unsigned int)total;
                if (write(s, &out, sizeof out) != (ssize_t)sizeof out)
                        _exit(3);
                close(s);
                _exit(good ? 0 : 1);
        }
        close(l);
        c = socket(AF_INET, SOCK_STREAM, 0);
        t0 = now_ms();
        if (c < 0 || connect(c, (struct sockaddr *)&a, sizeof a) < 0) {
                check("bulk", 0, "connect failed");
                return 1;
        }
        {
                static unsigned char buf[BULK];
                long done = 0;
                unsigned int back = 0;

                for (long i = 0; i < BULK; i++)
                        buf[i] = pat(i);
                while (done < BULK) {
                        ssize_t w = write(c, buf + done, (size_t)(BULK - done));
                        if (w <= 0) {
                                bad++;
                                break;
                        }
                        done += w;
                }
                shutdown(c, SHUT_WR);
                bad += read(c, &back, sizeof back) != (ssize_t)sizeof back || back != BULK;
        }
        t1 = now_ms();
        close(c);
        waitpid(kid, &status, 0);
        bad += !WIFEXITED(status) || WEXITSTATUS(status) != 0;
        fmt(d, sizeof d, "%d failed: 512 KiB verified by the forked server in %ld ms", bad, t1 - t0);
        check("bulk", bad == 0, d);
        return bad;
}

/* ---- refused ------------------------------------------------------------ */

static int sc_refused(void)
{
        struct sockaddr_in a = lo(1);
        int s = socket(AF_INET, SOCK_STREAM, 0);
        int bad = 0;
        char d[64];

        bad += !expect(ec(connect(s, (struct sockaddr *)&a, sizeof a)), -ECONNREFUSED);
        close(s);
        fmt(d, sizeof d, "%d failed: connect to a closed port", bad);
        check("refused", bad == 0, d);
        return bad;
}

/* ---- nonblock ----------------------------------------------------------- */

static int sc_nonblock(void)
{
        int l = listener(), c, s, err = -1, bad = 0;
        struct sockaddr_in a;
        struct pollfd p;
        socklen_t el = sizeof err;
        char b[8], d[128];
        long r;

        if (l < 0) {
                check("nonblock", 0, "listen failed");
                return 1;
        }
        a = lo(port_of(l));
        fcntl(l, F_SETFL, fcntl(l, F_GETFL) | O_NONBLOCK);
        bad += !expect(ec(accept(l, NULL, NULL)), -EAGAIN);
        c = socket(AF_INET, SOCK_STREAM | SOCK_NONBLOCK, 0);
        r = ec(connect(c, (struct sockaddr *)&a, sizeof a));
        bad += !(r == -EINPROGRESS || r == 0);
        p.fd = c;
        p.events = POLLOUT;
        bad += poll(&p, 1, 3000) != 1 || !(p.revents & POLLOUT);
        bad += getsockopt(c, SOL_SOCKET, SO_ERROR, &err, &el) != 0 || err != 0;
        r = ec(connect(c, (struct sockaddr *)&a, sizeof a));
        bad += !(r == -EISCONN || r == 0); /* Linux reports the first repeat as 0 */
        p.fd = l;
        p.events = POLLIN;
        bad += poll(&p, 1, 3000) != 1 || !(p.revents & POLLIN);
        s = accept(l, NULL, NULL);
        bad += s < 0;
        bad += !expect(ec(recv(c, b, sizeof b, MSG_DONTWAIT)), -EAGAIN);
        p.fd = c;
        p.events = POLLIN;
        bad += poll(&p, 1, 100) != 0; /* nothing yet */
        bad += write(s, "hi", 2) != 2;
        bad += poll(&p, 1, 3000) != 1 || !(p.revents & POLLIN);
        bad += recv(c, b, sizeof b, 0) != 2;
        close(s);
        p.events = POLLIN;
        bad += poll(&p, 1, 3000) != 1 || !(p.revents & (POLLIN | POLLHUP)); /* the close is readable */
        bad += recv(c, b, sizeof b, 0) != 0;
        close(c);
        close(l);
        fmt(d, sizeof d, "%d failed: EAGAIN, EINPROGRESS, POLLOUT, SO_ERROR, EISCONN, POLLIN, POLLHUP", bad);
        check("nonblock", bad == 0, d);
        return bad;
}

/* ---- icmp --------------------------------------------------------------- */

/* Send one echo to `ip` over a ping socket and wait for the reply. */
static int ping_once(const char *ip, int wait_ms, int *skipped)
{
        unsigned char out[12] = { 8, 0, 0, 0, 0x12, 0x34, 0, 7, 'a', 'b', 'c', 'd' }, in[64];
        struct sockaddr_in a, from;
        struct timeval tv = { wait_ms / 1000, (wait_ms % 1000) * 1000 };
        socklen_t fl = sizeof from;
        int s = socket(AF_INET, SOCK_DGRAM, IPPROTO_ICMP), ok = 0;
        ssize_t n;

        *skipped = 0;
        if (s < 0) {
                *skipped = errno == EACCES || errno == EPERM;
                return 0;
        }
        memset(&a, 0, sizeof a);
        a.sin_family = AF_INET;
        inet_pton(AF_INET, ip, &a.sin_addr);
        setsockopt(s, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
        if (sendto(s, out, sizeof out, 0, (struct sockaddr *)&a, sizeof a) == (ssize_t)sizeof out) {
                n = recvfrom(s, in, sizeof in, 0, (struct sockaddr *)&from, &fl);
                /* type 0, the sequence and the payload come back (the id is the socket's on some systems) */
                ok = n == 12 && in[0] == 0 && in[7] == 7 && memcmp(in + 8, "abcd", 4) == 0 &&
                     from.sin_addr.s_addr == a.sin_addr.s_addr;
        }
        close(s);
        return ok;
}

static int sc_icmp(void)
{
        int skipped, ok = ping_once("127.0.0.1", 3000, &skipped);

        if (skipped) {
                check("icmp", 1, "skipped: ping sockets not permitted here");
                return 0;
        }
        check("icmp", ok, "echo to 127.0.0.1, reply with the same sequence and payload");
        return !ok;
}

/* ---- ifconf ------------------------------------------------------------- */

struct pifreq {
        char name[16];
        union {
                struct sockaddr_in addr;
                short flags;
                char pad[24];
        } u;
};

static int sc_ifconf(void)
{
        char buf[40 * 8];
        struct { int len; char *buf; } c = { sizeof buf, buf };
        struct pifreq r;
        int s = socket(AF_INET, SOCK_DGRAM, 0), bad = 0, found = 0;
        char d[96];

        bad += ioctl(s, PSIOCGIFCONF, &c) != 0;
        for (int i = 0; i + 40 <= c.len; i += 40) {
                struct pifreq *e = (struct pifreq *)(buf + i);
                if (strcmp(e->name, "lo") == 0 && e->u.addr.sin_addr.s_addr == htonl(INADDR_LOOPBACK))
                        found = 1;
        }
        bad += !found;
        memset(&r, 0, sizeof r);
        strcpy(r.name, "lo");
        bad += ioctl(s, PSIOCGIFADDR, &r) != 0 || r.u.addr.sin_addr.s_addr != htonl(INADDR_LOOPBACK);
        memset(&r, 0, sizeof r);
        strcpy(r.name, "lo");
        bad += ioctl(s, PSIOCGIFFLAGS, &r) != 0 || !(r.u.flags & PIFF_UP) || !(r.u.flags & PIFF_LOOPBACK);
        memset(&r, 0, sizeof r);
        strcpy(r.name, "nosuch0");
        bad += ioctl(s, PSIOCGIFADDR, &r) == 0;
        close(s);
        fmt(d, sizeof d, "%d failed: SIOCGIFCONF lists lo, SIOCGIFADDR, SIOCGIFFLAGS, unknown name", bad);
        check("ifconf", bad == 0, d);
        return bad;
}

/* ---- opts --------------------------------------------------------------- */

static int sc_opts(void)
{
        int t = socket(AF_INET, SOCK_STREAM, 0), u = socket(AF_INET, SOCK_DGRAM, 0);
        int v, one = 1, bad = 0, c = -1, l = -1, s;
        socklen_t vl = sizeof v;
        struct timeval tv = { 0, 200000 };
        char b[16], d[128];
        long t0, dt;

        bad += getsockopt(t, SOL_SOCKET, SO_TYPE, &v, &vl) != 0 || v != SOCK_STREAM;
        vl = sizeof v;
        bad += getsockopt(u, SOL_SOCKET, SO_TYPE, &v, &vl) != 0 || v != SOCK_DGRAM;
        vl = sizeof v;
        bad += getsockopt(t, SOL_SOCKET, SO_ERROR, &v, &vl) != 0 || v != 0;
        bad += setsockopt(t, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one) != 0;
        bad += setsockopt(t, SOL_SOCKET, SO_KEEPALIVE, &one, sizeof one) != 0;
        bad += setsockopt(t, IPPROTO_TCP, TCP_NODELAY, &one, sizeof one) != 0;
        vl = sizeof v;
        v = 0;
        bad += getsockopt(t, IPPROTO_TCP, TCP_NODELAY, &v, &vl) != 0 || v != 1;
        /* SO_RCVTIMEO turns a blocking recv into EAGAIN after the delay */
        bad += setsockopt(u, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv) != 0;
        {
                struct sockaddr_in a = lo(0);
                bad += bind(u, (struct sockaddr *)&a, sizeof a) != 0;
        }
        t0 = now_ms();
        bad += !expect(ec(recv(u, b, sizeof b, 0)), -EAGAIN);
        dt = now_ms() - t0;
        bad += dt < 150 || dt > 1500;
        /* FIONREAD counts the bytes waiting on a connection */
        s = tcp_pair(&c, &l);
        if (s < 0) {
                bad++;
        } else {
                bad += write(s, "12345", 5) != 5;
                usleep(30000);
                v = -1;
                bad += ioctl(c, FIONREAD, &v) != 0 || v != 5;
                close(s);
        }
        close(c);
        close(l);
        close(t);
        close(u);
        fmt(d, sizeof d, "%d failed: SO_TYPE, SO_ERROR, bool options, SO_RCVTIMEO (%ld ms), FIONREAD", bad, dt);
        check("opts", bad == 0, d);
        return bad;
}

/* ---- errors ------------------------------------------------------------- */

static int sc_errors(void)
{
        int c = -1, l = -1, s, bad = 0, u = socket(AF_INET, SOCK_DGRAM, 0), t = socket(AF_INET, SOCK_STREAM, 0);
        struct sockaddr_in a, other;
        char b[4], d[128];

        bad += ec(socket(AF_INET, SOCK_RAW, IPPROTO_ICMP)) >= 0; /* no raw sockets: any refusal will do */
        s = tcp_pair(&c, &l);
        if (s < 0) {
                bad++;
        } else {
                a = lo(port_of(l));
                bad += !expect(ec(connect(c, (struct sockaddr *)&a, sizeof a)), -EISCONN);
                other = lo(port_of(l));
                bad += !expect(ec(bind(t, (struct sockaddr *)&other, sizeof other)), -EADDRINUSE);
                close(s);
        }
        other = lo(0);
        inet_pton(AF_INET, "8.8.8.8", &other.sin_addr);
        bad += !expect(ec(bind(t, (struct sockaddr *)&other, sizeof other)), -EADDRNOTAVAIL);
        bad += !expect(ec(send(u, "x", 1, 0)), -EDESTADDRREQ);
        bad += !expect(ec(recv(t, b, sizeof b, MSG_DONTWAIT)), -ENOTCONN);
        bad += !expect(ec(listen(u, 1)), -EOPNOTSUPP);
        close(c);
        close(l);
        close(t);
        close(u);
        fmt(d, sizeof d, "%d failed: SOCK_RAW, EISCONN, EADDRINUSE, EADDRNOTAVAIL, EDESTADDRREQ, ENOTCONN", bad);
        check("errors", bad == 0, d);
        return bad;
}

/* ---- ip6 ---------------------------------------------------------------- */

static struct sockaddr_in6 lo6(int port)
{
        struct sockaddr_in6 a;

        memset(&a, 0, sizeof a);
        a.sin6_family = AF_INET6;
        a.sin6_port = htons(port);
        a.sin6_addr.s6_addr[15] = 1;
        return a;
}

static int port6_of(int fd)
{
        struct sockaddr_in6 a;
        socklen_t l = sizeof a;

        return getsockname(fd, (struct sockaddr *)&a, &l) < 0 || l != sizeof a ? -1 : ntohs(a.sin6_port);
}

static int sc_ip6(void)
{
        static const unsigned char mapped[16] = { 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 127, 0, 0, 1 };
        int bad = 0, on = 1, l, c, s, u, v, o;
        struct sockaddr_in6 a = lo6(0), from;
        struct sockaddr_in a4;
        socklen_t fl = sizeof from;
        struct timeval tv = { 2, 0 };
        unsigned char m[16] = { 128, 0, 0, 0, 0x12, 0x34, 0, 1 };
        char b[16], d[128];

        /* a dual-stack listener: one IPv6 client, one IPv4 client */
        l = socket(AF_INET6, SOCK_STREAM, 0);
        a.sin6_addr = in6addr_any;
        bad += !expect(ec(bind(l, (struct sockaddr *)&a, sizeof a)), 0);
        bad += !expect(ec(listen(l, 4)), 0);
        a = lo6(port6_of(l));
        c = socket(AF_INET6, SOCK_STREAM, 0);
        bad += !expect(ec(connect(c, (struct sockaddr *)&a, sizeof a)), 0);
        s = accept(l, (struct sockaddr *)&from, &fl);
        bad += s < 0 || fl != sizeof from || memcmp(&from.sin6_addr, &a.sin6_addr, 16) || ntohs(from.sin6_port) != port6_of(c);
        bad += !expect(ec(send(c, "six", 3, 0)), 3);
        bad += recv(s, b, sizeof b, MSG_PEEK) != 3 || recv(s, b, sizeof b, 0) != 3 || memcmp(b, "six", 3);
        close(c);
        close(s);
        a4 = lo(port6_of(l));
        c = socket(AF_INET, SOCK_STREAM, 0);
        bad += !expect(ec(connect(c, (struct sockaddr *)&a4, sizeof a4)), 0);
        fl = sizeof from;
        s = accept(l, (struct sockaddr *)&from, &fl);
        bad += s < 0 || from.sin6_family != AF_INET6 || memcmp(&from.sin6_addr, mapped, 16);
        close(c);
        close(s);

        /* with IPV6_V6ONLY the IPv4 port stays free for another socket */
        o = socket(AF_INET6, SOCK_STREAM, 0);
        v = socket(AF_INET, SOCK_STREAM, 0);
        bad += !expect(ec(setsockopt(o, IPPROTO_IPV6, IPV6_V6ONLY, &on, sizeof on)), 0);
        a = lo6(0);
        a.sin6_addr = in6addr_any;
        bad += !expect(ec(bind(o, (struct sockaddr *)&a, sizeof a)), 0);
        a4 = lo(port6_of(o));
        bad += !expect(ec(bind(v, (struct sockaddr *)&a4, sizeof a4)), 0);
        close(o);
        close(v);
        close(l);

        /* UDP, peeking first */
        u = socket(AF_INET6, SOCK_DGRAM, 0);
        v = socket(AF_INET6, SOCK_DGRAM, 0);
        setsockopt(u, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
        a = lo6(0);
        bad += !expect(ec(bind(u, (struct sockaddr *)&a, sizeof a)), 0);
        a = lo6(port6_of(u));
        bad += !expect(ec(sendto(v, "dgram", 5, 0, (struct sockaddr *)&a, sizeof a)), 5);
        bad += recv(u, b, sizeof b, MSG_PEEK) != 5;
        fl = sizeof from;
        bad += recvfrom(u, b, sizeof b, 0, (struct sockaddr *)&from, &fl) != 5 || ntohs(from.sin6_port) != port6_of(v);
        close(u);
        close(v);

        /* an echo to ::1 */
        u = socket(AF_INET6, SOCK_DGRAM, 58);
        setsockopt(u, SOL_SOCKET, SO_RCVTIMEO, &tv, sizeof tv);
        a = lo6(0);
        bad += !expect(ec(sendto(u, m, sizeof m, 0, (struct sockaddr *)&a, sizeof a)), sizeof m);
        bad += recv(u, b, sizeof b, 0) != sizeof m || (unsigned char)b[0] != 129;
        close(u);

        fmt(d, sizeof d, "%d failed: ::1 TCP / UDP / echo, mapped IPv4 client, V6ONLY, MSG_PEEK", bad);
        check("ip6", bad == 0, d);
        return bad;
}

/* ---- net (needs the NIC) ------------------------------------------------ */

static int sc_net(void)
{
        int skipped, ok = ping_once("10.0.2.2", 3000, &skipped);

        check("net", ok, "echo to the gateway 10.0.2.2 over net0 (needs QEMU's user network)");
        return !ok;
}

int main(int argc, char **argv)
{
        int with_net = argc > 1 && strcmp(argv[1], "net") == 0;

        setvbuf(stdout, 0, _IONBF, 0);
        printf("inetsock (pid %ld): AF_INET sockets over loopback\n", (long)getpid());
        sc_udp();
        sc_tcp();
        sc_bulk();
        sc_refused();
        sc_nonblock();
        sc_icmp();
        sc_ifconf();
        sc_opts();
        sc_ip6();
        sc_errors();
        if (with_net)
                sc_net();
        if (fails == 0)
                printf("inetsock: all %d passed\n", 10 + with_net);
        else
                printf("inetsock: %d failure(s), FAILURES\n", fails);
        return fails ? 1 : 0;
}
