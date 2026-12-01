# pixman — step 3 of the Xorg port

```
ports/pixman/
├── build.sh                    fetch (+ patch) → setup → build →
│                               install → verify → test
├── pixmantest/pixmantest.c     the check program (19 checks)
└── README.md
```

Step 3 of `docs/XORG.md` section 3: **pixman 0.44.2**, the pixel-pushing
library under the X server's software path (`fb`, `shadow`, the render
extension, the `modesetting` driver on a shadow framebuffer).  `xorg-server`
does not configure without `pixman-1 >= 0.30`.  Like libdrm it is a meson
cross build against the `x86_64-prismos` toolchain (`make mlibc` first), and
it reuses libdrm's compiler driver, `ports/libdrm/prism-cc`.

## Usage

```
sh ports/pixman/build.sh                # every stage
sh ports/pixman/build.sh stage setup    # fetch setup build install verify test
make pixman                             # same thing, with a stamp
PIXMAN_LIBRARY=both make pixman         # also libpixman-1.so
PIXMAN_SIMD=off make pixman             # no mmx / sse2 / ssse3
PIXMAN_TLS=1 make pixman                # compiler TLS for the implementation cache
```

`PIXMAN_VER` (0.44.2), `PIXMAN_MIRROR` (`www.cairographics.org/releases`, then
`xorg.freedesktop.org/releases/individual/lib`), `--prefix` (toolchain),
`--src`, `--sysroot`, `--jobs`.  A `pixman-0.44.2.tar.gz` (or `.tar.xz`)
already in `build/xorg-src` is used as it is.  Host requirements: meson ≥ 0.59,
ninja, pkg-config, python3, curl, tar.

The result goes into the same sysroot as `ports/xorg` and `ports/libdrm`,
`build/xorg-native/sysroot`: `usr/include/pixman-1/*.h`,
`usr/lib/libpixman-1.a`, `pixman-1.pc`.  Nothing is installed into the image.

## What is in the port, and why

**No patch.**  On x86 pixman has no OS-specific code (its Linux branch reads
`/proc/self/auxv` to detect ARM features).  `fetch` still applies a
`patches/pixman-<ver>-prismos.patch` if one exists, so a gap found by the
first real build has a place to go.

**Options.**  Every other architecture's SIMD, OpenMP, libpng, GTK, demos,
tests, timers and gnuplot are off.  The option names are looked up in the
version's `meson_options.txt` and each gets the "off" value of its *type*
(`disabled` for a feature, `false` for a boolean), so the list survives an
option being renamed or retyped; one that is missing is skipped with a note.

**SIMD.**  `mmx`, `sse2` and `ssse3` stay on `auto`: pixman picks the
implementation at run time from `cpuid`, which is the thing most likely to
differ between the build machine and the kernel's idea of the CPU.  If the
first boot disagrees, `PIXMAN_SIMD=off` falls back to the generic C paths.

**TLS off by default.**  pixman caches its selected implementation in a
thread-local when it can.  The server is single threaded, and TLS inside a
static PIE is not proven on this toolchain yet (`dltest` covers a DSO), so
the first build keeps the cache in a plain global.

**Static by default**, like libdrm: an archive is the least risky output of
the toolchain's link recipe, and `xorg-server` links pixman into the server.

## What `verify` and `test` check

- the headers, `libpixman-1.a` and `pixman-1.pc` are in the sysroot, and
  `pkg-config pixman-1` says 0.44.2 (and is ≥ 0.30);
- the archive defines the 31 entry points `xorg-server` uses (regions,
  image creation and composite, fill, glyphs, transforms);
- `pixmantest` compiles against the installed headers and links against
  `libpixman-1.a` + `libc.a` with `prism-cc` — the closure check: pixman's
  libc and math needs are all answered by mlibc — and is stripped under the
  kernel's 4 MiB whole-file read.

`build/pixman-out/pixmantest` checks, with results known in advance: the
version string, `pixman_fill`, a solid `SRC` and a 50 % `OVER` composite,
`region32` intersect / union / contains-point / extents, and a 0.5×
bilinear transformed composite.  Copy it into the image and run it under
QEMU: it prints `pixmantest: 19/19 checks passed` and exits 0.

## Status

**Not run against the cross toolchain, and the 0.44.2 tarball was not
fetched** (the build sandbox could not reach the mirrors).  Checked on the
host: `build.sh` is valid `sh`, its option-type lookup reads multi-line
`option()` calls, all 31 symbols of the `verify` list are defined by a
system `libpixman-1.a` (0.42.2), and `pixmantest.c` compiles without
warnings and passes 19/19 against that system pixman.  What the first
`make pixman` will show: whether meson's probes all link through
`prism-cc`, whether the `has_function` checks (`sigaction`, `mprotect`,
`posix_memalign`, `getpagesize`, `gettimeofday`) find mlibc's, and whether
the `test` stage's link needs anything mlibc lacks.
