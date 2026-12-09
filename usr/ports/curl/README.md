# curl — port plan (not built yet)

What the kernel now offers for it: AF_INET `SOCK_STREAM` / `SOCK_DGRAM`,
non-blocking `connect` + `poll` + `getsockopt(SO_ERROR)`, `setsockopt`
(`TCP_NODELAY`, `SO_KEEPALIVE`, timeouts), `getsockname/getpeername`,
`/etc/hosts`, `/etc/resolv.conf` (the DHCP lease's DNS, via `/proc/resolv.conf`), `/etc/services`, `/etc/protocols`.
No IPv6, no `socketpair` over INET, no raw sockets, no TLS library.

## Recipe (same shape as ports/nano/build.sh: prism-cc, static first)

    ./configure --host=x86_64-prismos --prefix=/usr \
      --disable-shared --enable-static \
      --without-ssl --without-libpsl --without-zlib --without-brotli \
      --without-zstd --without-nghttp2 --without-libidn2 \
      --disable-ipv6 --disable-threaded-resolver --disable-ldap \
      --disable-manual --disable-docs --disable-ntlm-wb \
      --disable-unix-sockets --disable-pthreads --with-pic=no \
      ac_cv_func_fork=yes
    make -C lib && make -C src curl

Notes:
- `--disable-threaded-resolver`: use the plain `getaddrinfo` path (no threads
  needed). mlibc's resolver reads `/etc/hosts` and queries `nameserver` over
  UDP: **untested here**; if it fails, build curl with `--with-ares` or pass
  numeric hosts / use `--resolve host:port:ip` while debugging.
- curl uses `poll` (41), `getsockopt`, `fcntl(O_NONBLOCK)`, `getsockname`,
  `setsockopt(SO_KEEPALIVE/TCP_NODELAY)`: all present.
- HTTPS needs a TLS library port first (mbedTLS or BearSSL, plus a CA bundle
  in `/etc/ssl`) and a wall clock; start with plain `http://`.
- First test: `curl -v http://10.0.2.2:PORT/` against `python3 -m http.server`
  on the QEMU host, then a name through `nslookup`'s resolver.
