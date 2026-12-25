# openssh — OpenSSH 10.6p2 on OpenSSL's libcrypto

Cross-builds **OpenSSH portable 10.6p2** for x86_64-prismos as static PIEs,
on the libcrypto of `usr/ports/openssl` (`--with-ssl-dir`):

| where | programs |
|---|---|
| `/usr/bin` | `ssh scp sftp ssh-keygen ssh-keyscan ssh-agent ssh-add` |
| `/usr/sbin` | `sshd` |
| `/usr/libexec` | `sshd-session sshd-auth sftp-server` |

    make openssh                    # runs `make openssl` first; build/openssh-out
    make WITH_OPENSSH=1 root        # also put it in the image
    make OPENSSH_NO_CHROOT=1 openssh   # opt-in patch, see below

The image install is **opt-in** because the 11 programs weigh about 30 MB
(each one stays under the loader's 4 MiB cap; `build.sh verify` checks it) and
the root partition is 96 MiB. `WITH_OPENSSH=1` also adds the `sshd` account
(uid 74, home `/var/empty`), `/etc/ssh/{sshd,ssh}_config` and `/var/empty`, so
the default image — and the tests that read `/etc/passwd` — are unchanged.

- **Source**: git tag `V_10_6_P2` of github.com/openssh/openssh-portable, the
  commit pinned (`d449e66…`); the fetch refuses a tag that moved. (The
  release tarballs are not used: the checkout carries `configure`.)
- **Build**: out of tree on a copy; `config.sub` learns `prismos`; mtimes are
  normalised so the shipped `configure` is not regenerated; linked through
  `prism-cc` with `--gc-sections`.
- **Left out**: zlib (`Compression no`), PAM, shadow, `crypt(3)` (so **no
  password logins: public keys only**), utmp/wtmp/lastlog, libedit, SELinux,
  FIDO, PKCS#11, the seccomp-style sandbox.

## Using it on the target

    ssh-keygen -A                       # host keys, once
    mkdir -p ~/.ssh; cat id.pub >> ~/.ssh/authorized_keys; chmod 700 ~/.ssh; chmod 600 ~/.ssh/authorized_keys
    /usr/sbin/sshd                      # full path: sshd re-executes itself
    ssh -4 -p 2222 user@10.0.2.2 'uname -a'    # QEMU user-net: forward a port to the guest's 22

Both configs still say `AddressFamily inet`, from before PrismOS had IPv6;
`ssh -6` overrides it.

## Known gaps — read before expecting a login shell

These are kernel/libc facts found while porting, not port bugs:

1. **No `chroot(2)`** (no syscall, no mlibc sysdep). `sshd-auth` runs as root
   and `chroot("/var/empty")` is fatal, so a root `sshd` **will not accept
   connections**. `OPENSSH_NO_CHROOT=1` applies
   `patches/openssh-10.6p2-prismos-nochroot.patch`: when `chroot()` fails with
   ENOSYS the pre-auth child logs a warning and carries on **unconfined**
   (it still drops to the `sshd` user). That is a real weakening of OpenSSH's
   privilege separation: use it for bring-up, and prefer adding `chroot(2)`.
2. **No pty** (no `/dev/ptmx`, no `openpty`). `ssh host command`, `scp` and
   `sftp` can work; an interactive shell (`ssh -t`, plain `ssh host`) cannot:
   sshd answers "PTY allocation request failed".
3. No `zlib`, no `socketpair` over INET (OpenSSH only needs AF_UNIX).
4. Wall clock: certificate/known-hosts expiry checks assume sane time.

## Status

Verified on a Linux host with a plain `gcc` stand-in, **same configure
arguments as `build.sh`**: configure, build of all 11 programs, the optional
patch (compiles with and without the macro), key generation (ed25519, RSA,
ECDSA, encrypted keys), a loopback `ssh`/`scp` session with ed25519 and RSA
keys and a 20 MB transfer. **Not verified**: the build through the
`x86_64-prismos` toolchain (needs `make mlibc`), and anything on the running
kernel — in particular whether mlibc provides everything OpenSSH links
against (`getpwnam`, `setgroups`, `getaddrinfo`, `poll`, AF_UNIX
`socketpair`, ...). Expect a first-run list of missing symbols.
