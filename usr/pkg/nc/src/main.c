/* SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * nc -- a small netcat for TCP.
 *
 *   nc [-w secs] <host> <port>       connect; stdin -> socket, socket -> stdout
 *   nc -z <host> <port>              only test that the port accepts
 *   nc -l <port>                     listen, accept one connection, relay it
 *
 * Ends when the peer closes.  End of input on stdin shuts down the sending
 * side (the peer sees EOF) and the program keeps reading until the peer is
 * done, so `printf 'GET / HTTP/1.0\r\n\r\n' | nc host 80` works.
 */
#define _GNU_SOURCE
#include <arpa/inet.h>
#include <errno.h>
#include <netdb.h>
#include <netinet/in.h>
#include <netinet/tcp.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <unistd.h>

static int resolve(const char *host, struct in_addr *out)
{
    struct addrinfo hints, *res = NULL;

    if (inet_pton(AF_INET, host, out) == 1)
        return 0;
    memset(&hints, 0, sizeof hints);
    hints.ai_family = AF_INET;
    hints.ai_socktype = SOCK_STREAM;
    if (getaddrinfo(host, NULL, &hints, &res) != 0 || !res)
        return -1;
    *out = ((struct sockaddr_in *)res->ai_addr)->sin_addr;
    freeaddrinfo(res);
    return 0;
}

static void write_all(int fd, const char *p, ssize_t n)
{
    while (n > 0) {
        ssize_t w = write(fd, p, (size_t)n);
        if (w <= 0)
            return;
        p += w;
        n -= w;
    }
}

static int relay(int s)
{
    struct pollfd p[2];
    char buf[4096];
    int in_open = 1;

    for (;;) {
        ssize_t n;
        p[0].fd = in_open ? 0 : -1;
        p[0].events = POLLIN;
        p[1].fd = s;
        p[1].events = POLLIN;
        if (poll(p, 2, -1) < 0) {
            if (errno == EINTR)
                continue;
            perror("nc: poll");
            return 1;
        }
        if (in_open && (p[0].revents & (POLLIN | POLLHUP))) {
            n = read(0, buf, sizeof buf);
            if (n > 0)
                write_all(s, buf, n);
            else {
                in_open = 0;
                shutdown(s, SHUT_WR);              /* the peer sees EOF, we keep reading */
            }
        }
        if (p[1].revents & (POLLIN | POLLHUP | POLLERR)) {
            n = read(s, buf, sizeof buf);
            if (n <= 0)
                return n < 0;
            write_all(1, buf, n);
        }
    }
}

int main(int argc, char **argv)
{
    int listen_mode = 0, zero = 0, wait_s = 0, i = 1, s, one = 1;
    struct sockaddr_in sa;

    for (; i < argc && argv[i][0] == '-' && argv[i][1]; i++) {
        if (strcmp(argv[i], "-l") == 0)
            listen_mode = 1;
        else if (strcmp(argv[i], "-z") == 0)
            zero = 1;
        else if (strcmp(argv[i], "-w") == 0 && i + 1 < argc)
            wait_s = atoi(argv[++i]);
        else
            goto usage;
    }
    memset(&sa, 0, sizeof sa);
    sa.sin_family = AF_INET;
    s = socket(AF_INET, SOCK_STREAM, 0);
    if (s < 0) {
        perror("nc: socket");
        return 1;
    }
    if (listen_mode) {
        int c;
        if (i + 1 != argc)
            goto usage;
        sa.sin_port = htons((unsigned short)atoi(argv[i]));
        setsockopt(s, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
        if (bind(s, (struct sockaddr *)&sa, sizeof sa) < 0 || listen(s, 1) < 0) {
            perror("nc: bind/listen");
            return 1;
        }
        c = accept4(s, NULL, NULL, 0);
        if (c < 0) {
            perror("nc: accept");
            return 1;
        }
        close(s);
        return relay(c);
    }
    if (i + 2 != argc)
        goto usage;
    if (resolve(argv[i], &sa.sin_addr) < 0) {
        fprintf(stderr, "nc: %s: name or service not known\n", argv[i]);
        return 1;
    }
    sa.sin_port = htons((unsigned short)atoi(argv[i + 1]));
    if (wait_s > 0) {
        struct timeval tv = { wait_s, 0 };
        setsockopt(s, SOL_SOCKET, SO_SNDTIMEO, &tv, sizeof tv);
    }
    if (connect(s, (struct sockaddr *)&sa, sizeof sa) < 0) {
        fprintf(stderr, "nc: connect to %s port %s failed: %s\n", argv[i], argv[i + 1], strerror(errno));
        return 1;
    }
    if (zero) {
        fprintf(stderr, "Connection to %s %s port succeeded\n", argv[i], argv[i + 1]);
        close(s);
        return 0;
    }
    setsockopt(s, IPPROTO_TCP, TCP_NODELAY, &one, sizeof one);
    return relay(s);
usage:
    fprintf(stderr, "usage: nc [-w secs] [-z] <host> <port>\n       nc -l <port>\n");
    return 1;
}
