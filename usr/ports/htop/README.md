# htop — interactive process viewer (upstream port)

```
ports/htop/
├── build.sh                          fetch → prism-cc driver → configure →
│                                     make → stage (stripped) → verify
└── patches/
    └── htop-3.5.3-prismos.patch      PrismOS fixes (no <syscall.h> in mlibc,
                                      no SYS_capget, fallback for missing
                                      /proc/<pid>/task/<pid>/stat)
```

Upstream htop 3.5.3 from <https://github.com/htop-dev/htop>, built as a
dynamic PIE against the ncurses 6.6 port (`libncursesw.so.6`, shipped in
`/usr/lib` by the nano/ncurses ports) and `libc.so`.

The three upstream edits are minimal:

- `linux/LinuxProcess.c` and `linux/LinuxProcessTable.c`: drop
  `#include <syscall.h>` — mlibc has no `syscall.h`/`syscall()`; the
  ioprio blocks are already guarded by `SYS_ioprio_*` (undefined), and
  the `SYS_capget` block is now guarded the same way.
- `LinuxProcessTable.c` `readStatFile`: PrismOS procfs has no `task/`
  subdirectories, so a failed read of `task/<pid>/stat` falls back to
  `stat`.

`make htop` stages `build/htop-out/htop`; `make root` installs it into
`/usr/bin/htop`.  PrismOS procfs supplies `/proc/stat`, `/proc/loadavg`,
`/proc/<pid>/{stat,statm,comm,status,cmdline,exe,cwd,fd}` in the Linux
layout htop parses.
