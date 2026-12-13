# xcore — the client-side core of the Xorg port

`make xcore` (after `make xorg`): `libpthread-stubs` 0.5, `libXau` 1.0.11,
`xcb-proto` 1.17.0, `libxcb` 1.17.0, `libX11` 1.8.10, static, into
`build/xorg-native/sysroot`, plus `build/xcore-out/xcoretest`.  It is what
`libxkbfile`, `xkbcomp` and `xinit` configure against (`x11.pc`).

Same recipe as `ports/xfont`: `prism-cc`, `--host=x86_64-prismos`, `config.sub`
taught the triplet, flags passed only if `configure --help` lists them.
Stages: `fetch pthreadstubs xau xcbproto xcb x11 verify test`.

Points specific to this port (see the header of `build.sh`):

- `libpthread-stubs` and `xcb-proto` are architecture-independent and built
  with the host's tools, without `--host`.
- libxcb's configure runs the **host python** on xcb-proto's generator and
  reads `pythondir` / `xcbincludedir` from `xcb-proto.pc`; pkg-config does not
  rebase variables on the sysroot, so the `.pc`'s `prefix=` is rewritten to
  the sysroot after install.
- libX11 compiles a native `makekeys` (`CC_FOR_BUILD`, the host `cc`) and
  reads `X11/keysymdef.h` through `--with-keysymdefdir` on the sysroot.

`xcoretest` needs no X server: `XauFileName`, `xcb_connect` to a display
nobody serves (clean failure), `XOpenDisplay` returning NULL, `XDisplayName`,
and two keysym lookups that exercise the `makekeys` tables.  It passes 7/7
against the host's libX11; on PrismOS it must print
`xcoretest: 7/7 checks passed`.

## Status

Written and checked on the host only (script syntax, offline fetch,
`xcoretest.c` against the host libX11).  **Not yet run against the cross
toolchain.**
