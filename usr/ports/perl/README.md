# perl

Perl 5.44.0, in the dev image only: OpenSSL's `Configure` and the scripts that
write its headers are Perl.  `make perl` builds and verifies it.

| Path | What |
|------|------|
| `build.sh` | the recipe, the same on Linux and on PrismOS |
| `config.sh` | what Perl's `Configure` answered on PrismOS |
| `prismos.sh` | its hints file, `hints/prismos.sh` in the source tree |

- `Configure` runs what it compiles, so it needs PrismOS.  Both builds start
  from the recorded `config.sh` instead.  After a change of version or of
  mlibc, renew it in the dev image and bring the file back:

      sh usr/ports/toolchain/native.sh
      sh usr/ports/perl/build.sh stage configure

- On Linux a perl of the same version, built for the host, runs the scripts of
  the build.
- One program on the shared libc, the C modules linked in: no `dlopen` of
  modules, a CPAN module written in C does not load.
- **Left out**: the manual, the archives to link another perl, locales.
