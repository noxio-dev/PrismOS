# openssl — OpenSSL 3.5 (libcrypto), static, for the other ports

Cross-builds **OpenSSL 3.5.10 (LTS)** for x86_64-prismos as static archives
(`libcrypto.a`, `libssl.a`) into `build/openssl-out/sysroot/usr/{include,lib}`.
Nothing of it ships in the image: its consumer is `usr/ports/openssh`, which
welds `libcrypto.a` into each of its static PIEs. It is also the TLS library
`usr/ports/curl` was waiting for (the kernel has TCP, the port plan says "no
TLS library").

    make openssl            # fetch, build, stage, verify
    sh usr/ports/openssl/build.sh stage verify

- **Source**: the `openssl-3.5.10.tar.gz` GitHub release, checked against a
  pinned SHA-256 before it is unpacked. Changing `OPENSSL_VER` needs
  `OPENSSL_SHA256` too.
- **Recipe**: OpenSSL's `Configure linux-x86_64` through `prism-cc` (same
  driver as `usr/ports/userland`), `no-asm no-threads no-dso no-async
  no-secure-memory no-engine no-module no-apps ...`, `-Os` with
  `-ffunction-sections` so the consumer's `--gc-sections` can trim it. The
  algorithm set is cut down to what OpenSSH uses (RSA, ECDSA, Ed25519/X25519,
  DH, AES, 3DES, SHA-1/2/3, MD5, HMAC, PBKDF2/HKDF, X.509/PEM); the list is in
  `build.sh`.
- **Entropy**: `--with-rand-seed=devrandom` (`/dev/urandom`, which the kernel
  serves from its ChaCha20 CSPRNG). The `os` seed source is Linux-specific.
- **Host requirements**: perl (OpenSSL's Configure), curl, tar, sha256sum.

## Status

The build recipe was checked on a Linux host with the same `Configure` options
and a plain `gcc` (libcrypto builds, OpenSSH links against it and runs key
generation, a loopback ssh session, scp and a 20 MB transfer). It has **not**
been run through the `x86_64-prismos` toolchain: that needs `make mlibc`.
Expect to iterate on the first real run.
