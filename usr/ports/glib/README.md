# The GLib/GIO foundation for PrismOS

`usr/ports/glib` cross-builds the base library stack the GTK3/XFCE chain
needs and installs it into the shared port sysroot,
`build/xorg-native/sysroot`:

| package | version | build system | what |
|---|---|---|---|
| `compat` | — | compile | minimal `iconv` (UTF-8/ASCII/ISO-8859-1) and `libintl` (identity) shims + `.pc` files |
| `libffi` | 3.4.7 | autotools | `libffi.so` / `libffi.a`, `libffi.pc` |
| `pcre2` | 10.45 | autotools | 8-bit `libpcre2-8` + `libpcre2-posix`, no JIT, `.pc` |
| `glib` | 2.82.4 | meson | GLib, GObject, GIO, GModule, GThread, GIRepository (static + shared) |

mlibc has no `iconv` and no gettext runtime, so the first stage provides
them: `iconv.h` / `libintl.h`, PIC static archives (so they can be linked
into the GLib DSOs) and `iconv.pc` / `intl.pc`.  iconv converts between
UTF-8, ASCII and ISO-8859-1 and rejects anything else with `EINVAL`, which
makes GLib use its own UTF-8 paths.  `libintl` is the identity translation
(GLib links and calls it unconditionally).  Both are offline, no external
source.

The build uses the same compiler driver as the X server port,
`usr/ports/xserver/prism-dyncc`: DSOs link through `prism-cc -shared`, and
the installed libraries land next to zlib, pixman, freetype, X11... in the
port sysroot.  Autotools packages are configured `--host=x86_64-prismos`
after their `config.sub` was taught the triplet and their generated
`configure` learned libtool's shared-library `prismos*` case.  GLib is
configured with a meson cross file (`sys_root`, `pkg_config_libdir`, compiler
include/link flags pointing at the sysroot).  Its `gvdb` copylib is the
in-tree `subprojects/gvdb`; meson fetches nothing.

GLib options turned off because the sysroot has no such dependencies or the
feature is not wanted: `libmount`, `selinux`, `xattr`, `dtrace`,
`systemtap`, `sysprof`, `libelf`, introspection, man pages/docs,
tests/installed tests, `nls`, `oss_fuzz`.  Build dependencies used:
`zlib` (from `usr/ports/xfont`), `libffi`, `libpcre2-8`, `iconv`, `intl`.

`patches/glib-2.82.4-prismos.patch` teaches GLib two things: a unix socket
gives the peer's identity (`SO_PEERCRED`, which GDBus authenticates with), and
`statx` is not there.  The cross file also turns off `fallocate` and
`inotify_init1`, which mlibc declares but cannot do: GLib then watches a file
by reading its state every 5 s, and refuses to watch a directory
(`g_file_monitor_directory` returns an error) until the kernel has inotify.

## Usage

```
make glib                      # runs every stage
sh usr/ports/glib/build.sh stage fetch
sh usr/ports/glib/build.sh stage compat
sh usr/ports/glib/build.sh stage libffi
sh usr/ports/glib/build.sh stage pcre2
sh usr/ports/glib/build.sh stage glib
sh usr/ports/glib/build.sh stage verify
sh usr/ports/glib/build.sh stage test
```

Requires the toolchain and mlibc sysroot (`make mlibc`), and zlib
(`make xfont`, or `make glib` pulls `usr/ports/glib/build.sh` after
`xfont.stamp`).  Available versions can be overridden with `LIBFFI_VER`,
`PCRE2_VER` and `GLIB_VER`.

Tarballs are downloaded into `build/xorg-src` (already-present archives are
reused, so builds work offline once fetched).  Intermediate work lives in
`build/glib-native`; the test artifact in `build/glib-out`.

## Product in the sysroot

- headers: `iconv.h`, `libintl.h`, `ffi.h`, `ffitarget.h`, `pcre2.h`,
  `pcre2posix.h`, `glib-2.0/...`
- libraries: `libiconv.a`, `libintl.a`, `libffi.{a,so*}`, `libpcre2-8.{a,so*}`,
  `libpcre2-posix.{a,so*}`, `libglib-2.0.{a,so*}`, `libgobject-2.0.{a,so*}`,
  `libgio-2.0.{a,so*}`, `libgmodule-2.0.{a,so*}`, `libgthread-2.0.{a,so*}`,
  `libgirepository-2.0.{a,so*}`
- pkg-config: `glib-2.0.pc`, `gobject-2.0.pc`, `gio-2.0.pc`,
  `gio-unix-2.0.pc`, `gmodule-2.0.pc`, `gmodule-no-export-2.0.pc`,
  `gmodule-export-2.0.pc`, `gthread-2.0.pc`, `libffi.pc`, `libpcre2-8.pc`,
  `libpcre2-posix.pc`, `iconv.pc`, `intl.pc`
- tools (not in the image yet): `glib-compile-schemas`,
  `glib-compile-resources`, `gio`, `gdbus`, `gresource`, `gsettings`,
  `gapplication`, ...

The verify stage checks the headers, libraries, `.pc` versions, the
`pkg-config --static` closure and the exported symbols of every archive.

The test stage builds `build/glib-out/glibtest`, a dynamic PIE linked
against the four sysroot DSOs (`libglib`, `libgobject`, `libgmodule`,
`libgio`).  Its parts are `glib`, `mainloop`, `gobject`, `gio`, `gmodule`,
`threads` (thread pool, main loop woken by a thread), `spawn` (child
processes), `text` (charsets, `GRegex`, dates), `async` (worker threads, unix
sockets, peer credentials) and `monitor` (a file change, up to 6 s).
`glibtest` runs them all; `glibtest spawn text` runs those and lists each
check.  Copy it into the image and run it under QEMU; it
prints `glibtest: N/N checks passed` and exits 0.  When `WITH_XORG=1`,
`mk/image.mk` copies the sysroot's `*.so*` (including these libraries) into
the root image's `/usr/lib`.
