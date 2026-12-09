# bash — GNU bash 5.3, the real shell

```
ports/bash/
├── build.sh     the port: fetch → the prism-cc driver → configure / make
│                (bash + bundled readline + bundled termcap) → stage
│                (stripped, the cross strip; the termcap, the host tic)
│                → verify (loader contract + symbols, prism_emu smoke,
│                the static shape at the deliverable)
└── README.md    this file
```

Phase 3.4 gave the system a shell — BusyBox's `ash` — because a shell was
on the critical path to a usable session.  Bash is the next step: the
shell people actually ask for, with the expansion, arrays, `[[ ]]`,
brace expansion, `printf`, traps and job control that scripts expect.
It is one static PIE in `/usr/bin/bash`, 2.2 MiB stripped, under the
kernel's 4 MiB whole-file read.

**One program, three welded layers.**  Bash cannot be split the way nano
was: readline is part of its source tree.  The port builds:

- `bash` — parse, expand, execute, jobs;
- `lib/readline` — the line editor, linked in;
- `lib/termcap` — bash's own GNU termcap, linked in.

There is no ncurses dependency.  `bash_cv_termcap_lib=gnutermcap` tells
configure to choose the bundled termcap instead of probing `-ltermcap` /
`-ltinfo` / `-lncurses` (which mlibc does not have and the port does not
want to build again).  The one thing the image owes that termcap is a
database: `build/bash-out/termcap` is compiled by the **host** `tic -C`
(terminfo → termcap) from [`ports/nano/prism.src`](../nano/prism.src),
the faithful description of the console; `make root` installs it as
`/etc/termcap`.  Without it bash still runs, but readline falls back to a
dumb terminal and loses the line editor.  The terminfo entry nano ships
in `/usr/share/terminfo/p/prism` is not read by bash's termcap path.

**The cross answers.**  Configure cannot run target programs, and two of
its guessed defaults are wrong for PrismOS:

- `bash_cv_wexitstatus_offset=8` — mlibc uses the Linux wait status
  encoding (exit code in bits 8..15), and bash keeps its job table in
  that shape.  The cross default, 0, would make `$?` always read 0.
  `tests/bash_test.py` pins the opposite: the `status` script exits 7
  and the runner must see 7.
- `bash_cv_termcap_lib=gnutermcap` — the bundled termcap, see above.

`bash_cv_sys_named_pipes=missing` is honest: the kernel has `pipe(2)` but
no `mkfifo`, so bash uses `/dev/fd` for process substitution.
`bash_cv_job_control_missing=present` agrees with configure's own compile
probe (the terms, signals and `waitpid` are all there).

**The mlibc gaps bash found.**  Bash's start-up path reads the real /
effective / saved identity triple (`uidget()`, for its setuid check) and
asks for the host name (for `\h` in the prompt).  The mlibc port had
`getuid` / `geteuid` / `getgid` / `getegid` but not:

- `getresuid` / `getresgid` (and `setresuid` / `setresgid`) — syscalls
  80..83, all already on the kernel's PCB; the tags and sysdeps now map
  them exactly;
- `gethostname` — the kernel has no separate call; the sysdep reads
  `uname(2)`'s `nodename`, the way Linux's gethostname is defined.

Those live in [`ports/mlibc/sysdeps/prismos`](../mlibc), so every mlibc
program gets them, not just bash.

**The build.**  Out of tree in `build/bash-native/obj`; the shared source
cache `build/toolchain-src` keeps the tarball and one extracted tree.
The table generators (`mkbuiltins`, `mksignames`, `mksyntax`) are host
programs, built with `CC_FOR_BUILD`: the port passes `-std=gnu17` because
GCC 16 defaults to C23, where `bashansi.h`'s `typedef unsigned char bool`
is illegal.  The target build is `prism-cc`: the userland port's driver,
a compile through `x86_64-prismos-gcc` with the `do_prog` flags, a link
as the static-PIE sandwich (`Scrt1` / `crti` / `crtbeginS` / `libc.a` /
`crtendS` / `crtn`, `-z separate-code -z max-page-size=4096`, no
`PT_INTERP`, no `DT_NEEDED`).

**Verify.**  Three layers, all without QEMU:

1. `ports/toolchain/verify.sh` custom mode: the loader's static-PIE
   contract, plus the symbols that prove the three layers are there
   (`rl_initialize`, `tgetent`, `getresuid`, `getresgid`, `gethostname`).
2. `bash --version` and a builtins-only script under `prism_emu`, the
   repo's ptrace runner.  The runner is single-process by design: the
   script covers parameters, arithmetic, arrays, `[[ ]]`, brace
   expansion, functions, `case`, `printf`, `trap` and `$?` — no
   subshell, no external command.
3. The deliverable again: no `PT_INTERP`, no `DT_NEEDED`, 2.2 MiB, under
   the kernel's read cap.

`make bashtest` is the host-side proof in the style of `bintest` /
`busyboxtest`: every feature script runs under the emulator and under
the host's own bash, and stdout and exit status are compared text for
text.  The fork / pipeline / job-control half is QEMU's:
`tests/boot_test.py` runs a bash script in the serial session.

**Using it.**  `bash` is installed as `/usr/bin/bash`; `/usr/bin/sh`
stays BusyBox's `ash`, so the boot scripts and the existing tests keep
the shell they were written against.  To make bash your login shell, set
`/etc/passwd`'s shell field to `/usr/bin/bash` (or run `exec bash`).
Bash as a login shell reads `/etc/profile`, the same file ash does.
