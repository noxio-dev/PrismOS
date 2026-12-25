# btop — resource monitor (upstream port)

```
ports/btop/
├── build.sh                         fetch → configure header → compile all
│                                    src/*.cpp + src/linux/*.cpp → link
│                                    dynamic PIE → stage (stripped) → verify
└── patches/
    └── btop-1.4.8-prismos.patch     PrismOS fixes
```

Upstream btop 1.4.8 from <https://github.com/aristocratos/btop>, compiled
with the `x86_64-prismos-g++` cross compiler (`-std=c++23 -fPIE`) and linked
directly with `x86_64-prismos-ld` against `libstdc++.so.6`, `libm.so`,
`libgcc_s.so.1` and `libc.so` (all already shipped in `/usr/lib`).

The patch is deliberately minimal:

- `src/btop.cpp`: `clean_quit()` uses `pthread_join()` instead of Linux-only
  `pthread_timedjoin_np()` (not in mlibc), mirroring the Apple/BSD branch.
- `src/btop.cpp`, `btop_config.{cpp,hpp}`, `btop_draw.cpp`, `btop_menu.cpp`:
  `__linux__` guards extended to `defined(__linux__) || defined(__prismos__)`.
  The PrismOS compiler defines `__prismos__`, not `__linux__`; without this
  `Config::strings` lacks `freq_mode` and `Config::getS("freq_mode")` throws
  `unordered_map::at` in `Shared::init()`.

- `src/btop.cpp`: no "No UTF-8 locale detected!" exit (see below).
- `src/btop_config.cpp`: graphs drawn with blocks by default, our fonts have
  no braille.

PrismOS procfs supplies `/proc/stat`, `/proc/meminfo`, `/proc/loadavg` and
`/proc/<pid>/{stat,statm,comm,cmdline,...}` in the Linux layout btop parses;
the mlibc port supplies `getloadavg()` and a (currently empty) `getifaddrs()`
so btop's collectors do not emit missing-sysdep warnings.

`make btop` stages `build/btop-out/btop`; `make root` installs it into
`/usr/bin/btop`.  mlibc's "C" locale is
UTF-8, so the patch drops btop's search for a UTF-8 locale.  btop requires a non-zero terminal size (`stty rows 24 cols 80`
on ttyS0, or the real console tty0).
