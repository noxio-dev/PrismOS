# xserver — milestone M4 of the Xorg port

```
ports/xserver/
├── build.sh                                fetch (+ patch) → deps → setup → build → install → verify
├── prism-dyncc                             the C compiler of the meson cross file
├── patches/xorg-server-21.1.12-prismos.patch
├── conf/xorg.conf                          modesetting on /dev/dri/card0, shadow fb
└── README.md
```

Step 5 of `docs/XORG.md` section 4: **xorg-server 21.1.12**, meson cross build,
`Xorg` + the `modesetting` driver + `libfb` / `libshadow`.  M4 is
`Xorg :0` starting and showing a gray background.

## Usage

```
make xorg xfont xcore xkbcvtfile pixman openssl     # the libraries
LIBDRM_LIBRARY=both make libdrm                      # modesetting_drv.so links libdrm.so.2
make xkbcomp                                         # the server execs xkbcomp at start-up
make xserver                                         # = sh ports/xserver/build.sh
```

Stages: `fetch deps setup build install verify`.  Result: `build/xserver-out/root`
(`usr/bin/Xorg`, `usr/lib/xorg/modules/...`, `usr/lib/libdrm.so.2*`,
`etc/X11/xorg.conf`).  Nothing is installed into the image or the mlibc sysroot
(step 8 of the table, image packaging, is not part of this port).  A
`xorg-server-21.1.12.tar.xz` in `build/xorg-src` is used as it is.

Test launch under PrismOS: `Xorg -nolisten tcp -nohotplug -noreset :0 vt1`
(and a `/var/lib/xkb` directory, plus the `xkbcomp` port's tree in the image).

## What is in the port, and why

**The patch** (122 lines, 7 files, one of them meson).  gcc defines `__prismos__`,
not `__linux__`, and meson's `host_machine.system()` is `prismos` (the libdrm cross
file's choice), so an unmodified server takes the "unknown OS" paths.

- `os-support/meson.build`: `prismos` takes the `linux` branch (`lnx_init.c`,
  `VTsw_usl.c`, `lnx_bell.c`, `lnx_kmod.c`, ...).  The kernel side was checked
  in docs/XORG.md (`VT_*`, `KDSETMODE`, `KDSKBMODE`).
- `xf86_OSlib.h`: `<sys/kd.h>`, `<sys/vt.h>`, `HAS_USL_VTS`.
- `lnx_video.c`: `xf86EnableIO()` succeeds without `iopl` / `ioperm` (neither exists
  on PrismOS) and without reading `/proc/ioports`, which upstream dereferences
  unchecked.  This answers the "to confirm at M4" item of docs/XORG.md: no kernel
  work, nothing in mlibc.
- `xf86AutoConfig.c`, `xf86Config.c`, `xf86str.h`: Linux defaults (modesetting
  as auto-config driver; XKB rules set `evdev`, what `xf86-input-evdev`'s keycodes need).
- `modesetting/driver.c`: **upstream 21.1.12 does not compile with `-Dpciaccess=false`
  and no platform bus** (`ms_device_match` undeclared; reproduced on the host with the
  pristine tarball).  PrismOS has neither (`/sys/bus/pci` is not served, no udev),
  so the device list is `NULL` and the card comes from the `kmsdev` option.

**prism-dyncc.**  `prism-cc` links static PIEs.  The server's modules bind their
undefined symbols against the server, so `Xorg` is a dynamic PIE (`/lib/ld.so`,
DT_NEEDED `libc.so`, `--export-dynamic`) — the recipe of `ports/toolchain`'s `dl`
stage, whose `dltest` proves the mechanism.  Everything else is delegated to
`prism-cc`; the order of `--whole-archive` / `--start-group` words is preserved.

**Options.** `udev`, `glamor`, `dri*`, `glx`, `pciaccess`, `int10`, `vgahw`, `agp`,
`xdmcp`, `secure-rpc`, `suid_wrapper` off; `sha1=libcrypto` (the `openssl` port;
the `deps` stage copies `libcrypto.a`, its `.pc` and the headers into the shared
sysroot); `fallback_input_driver=evdev`; `default_font_path=built-ins`;
`xkb_dir=/usr/share/X11/xkb`, `xkb_output_dir=/var/lib/xkb`.  Options a version
does not have (`xwayland` in 21.1.12) are skipped.  `-Db_lundef=false` as for libdrm.

## Status

Checked on the host only; **not run against the cross toolchain and not booted**:

- the patch applies to the pristine 21.1.12 tarball through `stage fetch`;
- the patched tree builds natively, 501/501 targets, with the same options
  (`-Dpciaccess=false`, no udev) — the pristine tree fails on modesetting;
- `meson setup` with a cross file declaring `system = 'prismos'` (host gcc)
  selects `lnx_init.c`, `lnx_video.c`, `VTsw_usl.c`, `lnx_bell.c`, `lnx_kmod.c`,
  `lnx_platform.c`, `pm_noop.c`, `agp_noop.c`, `fbdevhwstub.c`;
- shell scripts: `sh -n`, shellcheck.

What the first real run is likeliest to show: mlibc symbols the server wants
(`pthread_setname_np`, `setresuid`, `getpeereid` ...: the meson probes decide);
the rtld binding a module against the server's exports with a real 1 MB dynsym;
DRM master (`SET_MASTER` / `DROP_MASTER`) and dumb-buffer mapping on `/dev/dri/card0`;
and the console (`/dev/tty0`, `VT_SETMODE`) when the server takes vt1.
