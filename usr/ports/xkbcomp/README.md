# xkbcomp — keymap compiler and data for the Xorg port

```
ports/xkbcomp/
├── build.sh    fetch → xkbcomp → data → verify
└── README.md
```

Step 4 of `docs/XORG.md` section 4.  At start-up the X server execs
`xkbcomp` to compile the virtual core keyboard's keymap from
`/usr/share/X11/xkb`, **even with no input device**: without both, `Xorg` stops
with "Failed to activate virtual core keyboard", so M4 needs this port.

- `xkbcomp` 1.4.7: autotools, `--host=x86_64-prismos`, static PIE through
  `ports/libdrm/prism-cc`.  Links `libX11` and `libxkbfile` (`make xcore xkbcvtfile`);
  the link line is `pkg-config --static --libs x11 xkbfile` because the `.pc`
  files do not carry the static closure (libxcb, libXau).
- `xkeyboard-config` 2.43: data only, built with the **host's** meson into a DESTDIR.

```
make xkbcomp           # = sh ports/xkbcomp/build.sh; stages: fetch xkbcomp data verify
```

Result: `build/xkbcomp-out/root` — `usr/bin/xkbcomp`,
`usr/share/X11/xkb/{rules,keycodes,types,compat,symbols,geometry}`, an empty
`var/lib/xkb` (the server's writable `xkb_output_dir`).  Not installed into the image here.

## Status

Host only.  `stage data` + `stage verify` were run for real against
xkeyboard-config **2.41** (`XKBCONFIG_VER=2.41`, offline; 2.43 is the default and
untested): `rules/evdev`, `rules/base`, `keycodes/evdev`, `symbols/us` are installed.
`stage xkbcomp` is written but **never run**: the X.Org mirrors were unreachable
from where this was written, so the xkbcomp tarball was not fetched, and there is no
cross toolchain there either.
