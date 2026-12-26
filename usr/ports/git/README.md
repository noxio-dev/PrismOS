# git

git 2.98.0, with zlib 1.3.1, the libcurl of `usr/ports/curl` and the libssl of
`usr/ports/openssl` linked in: it needs nothing but the libc.  `make git`
builds and verifies it (`make WITH_GIT=0 root` leaves it out of the image),
`make gittest` uses it in the guest, `make gittest ONLINE=1` also clones over
HTTPS.

| Path | What |
|------|------|
| `/usr/bin/git` | the program |
| `/usr/libexec/git-core` | the HTTP(S) helper, `git-daemon`, the shell scripts (`git submodule`...) |
| `/usr/share/bash-completion/completions/git` | completion, to source from bash |

    git config --global user.name "..."      # before the first commit
    git config --global user.email "..."
    git clone https://github.com/...

- Both archives are checked against a sha256.
- `NO_MMAP`: the kernel's `mmap` copies what it maps, so git reads its packs in
  1 MiB windows.  To drop once there is a page cache.
- git uses the shared libc: mlibc has threads only there.
- **Left out**: Rust (optional in this version, required from git 3.0), Perl
  (`git send-email`, `git svn`...), Python (`git p4`), Tk (`gitk`), translations,
  iconv (commit messages are taken as UTF-8), `git imap-send`, the HTTP server
  side, the manual pages.
- `/tmp` is a 16 MiB tmpfs: clone somewhere else.
