# curl

curl 8.24.0, a static PIE on `usr/ports/openssl`'s libssl, with Mozilla's CA
certificates.  `make curl` builds and verifies it (`make WITH_CURL=0 root`
leaves it out of the image).

| Path | What |
|------|------|
| `/usr/bin/curl` | the program |
| `/etc/ssl/certs/ca-certificates.crt` | the CA bundle published by curl.se |
| `/etc/ssl/cert.pem` | the same, under OpenSSL's default name |

Both downloads are pinned by SHA-256 in `build.sh`.  The CA bundle has a date
in its name: refresh it from <https://curl.se/docs/caextract.html> now and
then (new URL and checksum), old roots expire.

    curl "https://www.google.com/search?q=prismos"
    curl -6 https://www.google.com/          # IPv6 only; -4 for IPv4

- **Protocols**: http, https, ftp, ftps, ws, wss, file.
- **Left out**: HTTP/2 and HTTP/3, compression (zlib, brotli, zstd), IDN,
  libpsl, LDAP, the manual.
- Certificates are checked against the wall clock (the RTC): a machine with a
  wrong date rejects every site.
- `/tmp` is a 16 MiB tmpfs: a bigger download there ends with error 23.
