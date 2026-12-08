/* SPDX-License-Identifier: GPL-3.0-or-later
 * Copyright (c) 2026 noxio-dev
 *
 * httpget -- fetch one URL over plain HTTP/1.0 (no TLS, no redirects).
 *
 *   httpget [-i] [-o file] http://host[:port]/path
 *
 * The body goes to stdout (or `file`); the status line goes to stderr.  -i
 * keeps the response headers in the output.  A first end-to-end test of the
 * TCP stack, and of name resolution, before porting a real client.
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

int main(int argc, char **argv)
{
    int headers = 0, i = 1, s;
    const char *outname = NULL, *url, *path;
    char host[256], req[1024], buf[4096];
    unsigned short port = 80;
    struct sockaddr_in sa;
    FILE *out = stdout;
    size_t hlen = 0;
    int in_head = 1, status_done = 0, total = 0;
    char head[8192];

    for (; i < argc && argv[i][0] == '-'; i++) {
        if (strcmp(argv[i], "-i") == 0)
            headers = 1;
        else if (strcmp(argv[i], "-o") == 0 && i + 1 < argc)
            outname = argv[++i];
        else
            goto usage;
    }
    if (i + 1 != argc)
        goto usage;
    url = argv[i];
    if (strncmp(url, "http://", 7) != 0) {
        fprintf(stderr, "httpget: only http:// URLs\n");
        return 1;
    }
    url += 7;
    path = strchr(url, '/');
    {
        size_t hl = path ? (size_t)(path - url) : strlen(url);
        char *colon;
        if (hl == 0 || hl >= sizeof host)
            goto usage;
        memcpy(host, url, hl);
        host[hl] = '\0';
        colon = strchr(host, ':');
        if (colon) {
            *colon = '\0';
            port = (unsigned short)atoi(colon + 1);
        }
    }
    if (!path)
        path = "/";
    memset(&sa, 0, sizeof sa);
    sa.sin_family = AF_INET;
    sa.sin_port = htons(port);
    if (resolve(host, &sa.sin_addr) < 0) {
        fprintf(stderr, "httpget: %s: name or service not known\n", host);
        return 1;
    }
    if (outname && !(out = fopen(outname, "wb"))) {
        perror("httpget: open output");
        return 1;
    }
    s = socket(AF_INET, SOCK_STREAM, 0);
    if (s < 0 || connect(s, (struct sockaddr *)&sa, sizeof sa) < 0) {
        fprintf(stderr, "httpget: cannot connect to %s:%d: %s\n", host, port, strerror(errno));
        return 1;
    }
    snprintf(req, sizeof req,
             "GET %s HTTP/1.0\r\nHost: %s\r\nUser-Agent: prism-httpget/0.1\r\nAccept: */*\r\nConnection: close\r\n\r\n",
             path, host);
    if (write(s, req, strlen(req)) < 0) {
        perror("httpget: write");
        return 1;
    }
    for (;;) {
        ssize_t n = read(s, buf, sizeof buf);
        if (n < 0) {
            perror("httpget: read");
            return 1;
        }
        if (n == 0)
            break;
        if (!in_head) {
            fwrite(buf, 1, (size_t)n, out);
            total += (int)n;
            continue;
        }
        /* Collect the header block until the blank line. */
        if (hlen + (size_t)n > sizeof head)
            n = (ssize_t)(sizeof head - hlen);
        memcpy(head + hlen, buf, (size_t)n);
        hlen += (size_t)n;
        for (size_t k = 0; k + 3 < hlen; k++) {
            if (memcmp(head + k, "\r\n\r\n", 4) == 0) {
                size_t body = k + 4;
                if (!status_done) {
                    char *eol = memchr(head, '\r', hlen);
                    if (eol) {
                        *eol = '\0';
                        fprintf(stderr, "%s\n", head);
                        *eol = '\r';
                    }
                    status_done = 1;
                }
                if (headers)
                    fwrite(head, 1, body, out);
                fwrite(head + body, 1, hlen - body, out);
                total += (int)(hlen - body);
                in_head = 0;
                break;
            }
        }
    }
    close(s);
    if (out != stdout)
        fclose(out);
    fprintf(stderr, "httpget: %d body bytes\n", total);
    return in_head ? 1 : 0;
usage:
    fprintf(stderr, "usage: httpget [-i] [-o file] http://host[:port]/path\n");
    return 1;
}
