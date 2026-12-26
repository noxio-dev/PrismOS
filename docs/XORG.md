# Xorg roadmap for PrismOS

Status and plan for running an X server (Xorg) on PrismOS.

**Where it stands**: Xorg 21.1.12 runs on PrismOS and starts at multi-user
boot (`startx.service`) with XFCE's panel and xfwm4 once `make xfce` is built (else xfwm4 or twm, xclock and three xterm).  Keyboard, mouse,
MIT-SHM and software GLX (Mesa) work.  Under QEMU/KVM the server starts in
about 0.3 s, and the three xterm are up about 2 s after the kernel starts.
What is left is in [section 5](#5-after-xorg).

Basis: analysis of the repository as read (Rust kernel, mlibc port,
`docs/ROADMAP.md`, `docs/SYSCALLS.md`).

## 1. Already in place

- [x] **DRM/KMS** `/dev/dri/card0` (simpledrm-like: 1 CRTC, 1 primary plane,
      dumb buffers, page flip, atomic) -- `sys/kern/src/drm/`
- [x] **evdev** `/dev/input/event0` (keyboard) and `event1` (PS/2 mouse)
- [x] **VT** `/dev/tty1..6`, `VT_*` / `KD_*` ioctls
- [x] **Minimal sysfs**: `/sys/dev/char`, `/sys/class/{drm,input,tty}`,
      `prismfb` platform device
- [x] **AF_UNIX `SOCK_STREAM`**: named + abstract, `SCM_RIGHTS`, `SO_PEERCRED`
- [x] `poll` / `select` / `epoll` (109-111)
- [x] mlibc, `ld.so`, `libc.so`, threads (`clone`, futex, TLS)
- [x] `x86_64-prismos` cross toolchain (binutils + gcc)

## 2. Missing kernel / ABI pieces

### 2.1 Signals
- [x] `SA_SIGINFO` (siginfo + ucontext passed to the handler)
- [x] `sigaltstack` + `SA_ONSTACK` (syscall 112)
- [x] `SIGIO`: `F_SETOWN`, `F_SETSIG`, `O_ASYNC` (edge-triggered, probed in process context at syscall return and after a park; mlibc `Fcntl` already passes the commands through; host tests `make sigiotest`)

### 2.2 Shared memory
- [x] `MAP_SHARED` on tmpfs files (file frames mapped directly; other file systems answer `-ENODEV`, a real page cache stays optional)
- [x] `ftruncate` / `truncate` / `fallocate` (syscalls 113..115)
- [x] `/dev/shm` (tmpfs, 32 MiB) + `memfd_create` (116); `shm_open` = mlibc's open on `/dev/shm`, **to verify at mlibc build time**; unlinked-but-open files stay alive
- [x] SysV `shmget` / `shmat` / `shmdt` / `shmctl` (141..144, MIT-SHM: segments are anonymous `/dev/shm` files mapped `MAP_SHARED` like `mmap` does, so attachers and fork children share the same frames; `IPC_RMID` is deferred to the last detach, attachments follow `fork` / `munmap` / `exit` / `execve`; `IPC_STAT` / `IPC_SET` / `IPC_INFO` / `SHM_INFO` / `SHM_STAT`, `SHM_RDONLY` / `SHM_RND` / `SHM_REMAP`; rules in `user/shm_core.rs`, host tests `make shmsysvtest`; mlibc sysdeps `Shmget` / `Shmat` / `Shmdt` / `Shmctl` wired)

### 2.3 Event descriptors
- [x] `eventfd` (`eventfd2`, 124: counter, semaphore mode, O_NONBLOCK, poll / epoll readiness; host tests `make eventfdtest`; mlibc sysdep `EventfdCreate` wired)
- [x] `signalfd` (`signalfd4`, 129: mask update on an existing fd, 128-byte `signalfd_siginfo` records, poll / epoll readiness; blocked signals now stay pending whatever their disposition; host tests `make signalfdtest`; mlibc sysdep `SignalfdCreate` wired, mask shifted like every other)
- [x] `timerfd` (`timerfd_create` / `timerfd_settime` / `timerfd_gettime`, 126..128: CLOCK_REALTIME / MONOTONIC / BOOTTIME, one-shot and periodic, absolute and relative, poll / epoll readiness; host tests `make timerfdtest`; mlibc sysdeps `TimerfdCreate` / `TimerfdSettime` / `TimerfdGettime` wired)
- [x] `epoll_pwait` (125: mask swap, restored after the handler on `-EINTR` via `SignalState::saved_mask`; mlibc `EpollPwait` now sends a real mask to 125 (shifted to the kernel's bit order); a null mask stays the plain 111)

### 2.4 Miscellaneous syscalls
- [x] `getrlimit` / `setrlimit` / `prlimit64` (117..119, kernel side: stored and
      reported, **not enforced**; defaults are the real system sizes; mlibc `GetRlimit` / `SetRlimit` wired -- mlibc has no
      prlimit tag, so 119 stays reachable only through `syscall()`)
- [x] `mlock` / `munlock` (120, 121: pins the range against swap; mlibc `Mlock` / `Munlock`
      wired; no `mlockall` tag, no kernel call)
- [x] `sched_getaffinity` / `sched_setaffinity` (122, 123: one CPU, mask `0x1`);
      `sched_yield` is the existing syscall 4 (`Yield` sysdep already there);
      mlibc `GetAffinity` / `SetAffinity` wired (the rest of the caller's `cpu_set_t` is zeroed;
      mlibc v7.0.0's `sched_setaffinity` aborted with "Not implemented", the patch now routes
      it to the sysdep); the `*_thread*` affinity tags stay absent (the kernel takes a pid)
- [x] mlibc `Truncate` / `Fallocate` / `MemfdCreate` (114..116) wired next to `Ftruncate`
- [x] `O_DIRECTORY` (0x2000, kernel `open`; mlibc `OpenDir` uses it, no stat round trip)
- [x] `*at()` calls (130..140: `openat`, `fstatat`, `mkdirat`, `unlinkat`, `readlinkat`, `renameat`, `symlinkat`, `linkat`, `faccessat`, `fchmodat`, `fchownat`; the dirfd base is the path the directory was opened by; mlibc `Openat` / `Mkdirat` / `Readlinkat` / `Renameat` / `Symlinkat` / `Linkat` / `Fchmodat` added, `Stat` fd_path / `Faccessat` / `Fchownat` / `Unlinkat` now send any dirfd to the kernel; `utimensat` stays `AT_FDCWD` only)

### 2.4b Networking / hardware discovery
- [ ] `SOCK_DGRAM` / `SOCK_SEQPACKET` on AF_UNIX
- [ ] `AF_NETLINK` (uevent) -- not needed so far, only if a real libudev/libinput is wanted
- [x] `AF_INET` / `AF_INET6` sockets exist (syscalls 90-102); X over TCP is untested
- [ ] `/sys/bus/pci` (only if a `libpciaccess`-based driver is targeted)
- [x] udev: not needed, the server is built with `-Dudev=false` and `xorg.conf` names the devices

## 3. Userspace ports

Suggested build order:

1. [x] `xorgproto`, `xtrans`, `util-macros` -- port in `ports/xorg` (`make xorg`: host-tool install into
        `build/xorg-native/sysroot`, `pkg-config` + header check); **`xorgproto` 2024.1 built and verified**,
        `xtrans` and `util-macros` still to run (not needed by `xorgproto` itself)
2. [x] `libdrm` (no GPU drivers, e.g. `-Dintel=disabled` etc.) -- port in `ports/libdrm` (`make libdrm`: meson cross build,
        the `__linux__` branches taken for `__prismos__` by `patches/libdrm-2.4.124-prismos.patch`, static `libdrm.a` into
        `build/xorg-native/sysroot`, `drmtest` for M3); **built and run**: `drmtest` under PrismOS reports driver `prismfb` 1.0.0, 1 CRTC / 1 connector (`Virtual-1`, 1920x1080@60) and PASS (M3)
3. [x] `pixman` -- port in `ports/pixman` (`make pixman`: meson cross build of pixman 0.44.2 through libdrm's `prism-cc`,
        no patch needed on x86, other architectures' SIMD / OpenMP / libpng / GTK off, TLS off by default, static
        `libpixman-1.a` into `build/xorg-native/sysroot`, `pixmantest` (19 checks) for the first boot); **built and run**: pixman 0.44.2 cross-built, `pixmantest: 19/19 checks passed` under PrismOS
4. [x] `zlib`, `freetype`, `libfontenc`, `libXfont2` -- port in `ports/xfont` (`make xfont`: zlib 1.3.1, FreeType 2.13.3 (meson),
        libfontenc 1.1.8 and libXfont2 2.0.7 (autotools, `--host=x86_64-prismos`), static, into
        `build/xorg-native/sysroot`; `xfonttest` for the first boot).  **zlib was missing from this list**: nothing in the
        tree built it and both libfontenc and libXfont2 link it.  **Built and run**: `make xfont` completes against the
        cross toolchain (fontenc 1.1.8, xfont2 2.0.7, `xfont2 --static` closure `-lXfont2 -lm -lfontenc -lfreetype -lz`,
        17 `xfont2_*` exports) and `/usr/bin`-style `xfonttest` prints `9/9 checks passed` under PrismOS
5. [x] `libxcvt` -- port `ports/xkbcvtfile` (stage `xcvt`), built static.  Its meson.build declares the library with
        `shared_library()`, so `-Ddefault_library=static` was not enough: the port rewrites it to `library()`
6. [x] client-side core, `ports/xcore` (`make xcore`):
        `libpthread-stubs`, `libXau`, `xcb-proto`, `libxcb`, `libX11`.
        Built and validated under PrismOS through working X11 clients
        (`xterm`, `xeyes`) and `xdpyinfo`.
6b. [x] `libxkbfile` (`ports/xkbcvtfile`, stage `xkbfile`) -- **after step 6**, a hard `xorg-server` dependency
7. [x] `xkbcomp` + `xkeyboard-config` (the server execs `xkbcomp` at start-up to compile keymaps) -- port `ports/xkbcomp`
        (`make xkbcomp`).  Runs under PrismOS at every server start
8. [x] `xorg-server` -- port `ports/xserver`:
        21.1.12, `prismos` patch, dynamic PIE.
        Built and booted under PrismOS. Xorg creates
        `/tmp/.X11-unix/X0` (M4).
        Client connections validated with `xterm`, `xeyes`
        and `xdpyinfo` (M5).
        Keyboard and mouse input validated (M6).
        X11 windows displayed successfully (M7).
        MIT-SHM advertised by the server (M8).
9. [x] input driver: `xf86-input-evdev`
        Keyboard and mouse validated under PrismOS.
10. [x] `xinit` (`xinit` + `startx`, `ports/xinit`), `xauth` (`ports/xauth`)
11. [x] Mesa 24.3.4 (`ports/mesa`): software GLX (`libGL`, `swrast_dri.so`), `libglx.so` in the server, `glxgears`
12. [x] window manager and clients: `twm`, `xterm`, `xclock`, `xcalc`, `xeyes`, `xsetroot`, `xdpyinfo`, `feh`,
        `xclip` (the clipboard from the shell)
13. [x] keyboard layouts: `setxkbmap` and `xmodmap` (`ports/xkbtools`), Xlib locale data in `/usr/share/X11/locale`.
        Dead keys compose.  In `xterm`, Ctrl+Shift+C / Ctrl+Shift+V use the clipboard
14. [ ] build tooling: one shared cross file for `meson` (each xorg port still writes its own)

### 3.1 `xorg-server` configuration

The options `ports/xserver/build.sh` passes (the main ones; the script is the
reference):

```
-Dudev=false -Dudev_kms=false -Dpciaccess=false
-Dglx=true -Dglamor=false -Ddri1=false -Ddri2=false -Ddri3=false
-Dsecure-rpc=false -Dsystemd_logind=false -Dxdmcp=false
-Dxorg=true -Dxephyr=false -Dxnest=false -Dxvfb=false -Dxwayland=false
-Dfallback_input_driver=evdev -Ddefault_font_path=built-ins
-Dxkb_dir=/usr/share/X11/xkb -Dxkb_output_dir=/var/lib/xkb
```

Test launch: `Xorg -nolisten tcp -nohotplug -noreset :0 vt1`
with the image's `/etc/X11/xorg.conf` (`Driver "modesetting"`, `kmsdev
"/dev/dri/card0"`, evdev for input, `AutoAddDevices off`).

### 3.2 Module loading
- [x] `dlopen` / `dlsym` / `dlclose` / `dlerror` / `dladdr` in the mlibc port (Xorg's `.so` modules)
      **proven by the server itself**: the `Xorg` dynamic PIE boots and runs (M4).
      Nothing to write in the library: mlibc already carries them -- `dlfcn.cpp` in `libc.so` wraps the
      rtld's `__dlapi_*` exports in `ld.so`, and every sysdep the rtld calls (`Open`, `Read`, `Seek`,
      `VmMap`, `Close`, `TcbSet`, `Stat`) is implemented in `sysdeps/prismos` (not an `ENOSYS`).  The rtld binds eagerly, so a plain
      DSO needs no lazy-binding support; `-ldl` is mlibc's empty `libdl`, the symbols are in `libc.so`;
      the default search path is `/lib`, `/lib64`, `/usr/lib`, `/usr/lib64` (+ `LD_LIBRARY_PATH`).
      What was missing was a proof: `ports/toolchain/dltest` (`make dltest`, `build.sh stage dl`) builds
      `/usr/bin/dltest` (a dynamic PIE linked `--export-dynamic`) and `/usr/lib/libdlplug.so`, a plug-in
      shaped like an Xorg module (constructor, initialised data, relocated function-pointer table, imports
      from libc **and from the host executable**, a general-dynamic TLS variable); 16 checks, run by
      `boot_test.py`'s userland scenario (`dltest: 16/16 checks passed`).  The stage also asserts the
      exports and the ELF shape.  The same shape (dynamic PIE, host-executable imports, TLS) is proven
      in production by `Xorg` and its modules.
- plan B (`modesetting`, `fb`, `evdev` built statically into the server) was not needed

### 3.3 Critical path to `startx`

**All of it is done**; the table stays as the build order and dependency map
of the ports.

| # | Step | Needs | Gives |
|---|------|-------|-------|
| 1 | steps 1-4 of section 3 (`make xorg libdrm pixman xfont`) | `make mlibc` | `xfont2.pc`, `pixman-1.pc`, `libdrm.pc`, protocol headers |
| 2 | `libxcvt` | 1 | `libxcvt.pc`, `libxcvt.a` |
| 3 | `libpthread-stubs`, `libXau`, `xcb-proto`, `libxcb`, `libX11` (`make xcore`) | `xtrans`, `xorgproto` | `x11.pc`: needed by `libxkbfile`, `xkbcomp` and `xinit` |
| 3b | `libxkbfile` | 3 | `xkbfile.pc` |
| 4 | `xkbcomp`, `xkeyboard-config` | 3, 3b | keymap compiler + `/usr/share/X11/xkb` |
| 5 | `xorg-server` (3.1) | 1, 2, 3b, 4 | `Xorg`, `modesetting_drv.so`, `libfb.so`, `libshadow.so`, ... |
| 6 | `xf86-input-evdev` (+ `libevdev`, `mtdev`) | 5 | keyboard and mouse on `/dev/input/event0/1` |
| 7 | `xinit` (`startx`), `xauth`, a test client | 3, 5 | `startx` |
| 8 | image packaging (`make root`) | all | `/usr/bin/Xorg`, modules, xkb data, `xorg.conf` |

Notes on the order:

- **`libX11` is on the path even though the server does not link it**:
  `xkbcomp` and `xinit` do.  Without them the server starts, but nothing
  compiles a keymap and `startx` cannot wait for the server.
- **Fonts need no data files on first boot**: libXfont2's built-in fonts
  (`--enable-builtins`, on by default) provide `fixed` and `cursor`, which
  is what the server insists on.  `xfont2.pc` is therefore the only font
  requirement; no `fonts-misc` in the image yet.
- **`Xorg` is a dynamic PIE linked `--export-dynamic`** (plan A of 3.2):
  `modesetting_drv.so` and the `libfb` / `libshadow` modules are `dlopen`ed
  and bind to the server's own symbols.  `ports/toolchain/dltest` already
  exercises exactly this shape, and the 4 MiB executable cap is gone
  (phase 3, "streams each `PT_LOAD`"), so the server's size is not a
  constraint.
- **Decisions the first `meson setup` of `xorg-server` forces** -- now
  settled by the M4 build; keep the tarball's own `meson_options.txt` as the
  reference rather than this list (`libpciaccess` / PCI probe, SHA-1
  provider, `-Dxdmcp=false`, `libXau` in `os/auth.c`).

Kernel checks before M4 (a grep of `sys/kern/src` for each, not a boot):

- **present**: `VT_*` (`GETSTATE`, `OPENQRY`, `ACTIVATE`, `WAITACTIVE`,
  `SETMODE`), `KDSETMODE` / `KD_GRAPHICS`, `KDSKBMODE` (`K_RAW`, `K_OFF`),
  `/dev/tty0`, `/dev/console`, `setsid` + `TIOCSCTTY`, `EVIOCGRAB`,
  `EVIOCGBIT`, `/dev/urandom`, `uname`.
- **absent**: **`iopl` / `ioperm`**.  On x86 the server's `xf86EnableIO`
  asks for I/O port access; with the `modesetting` driver nothing needs the
  ports, and the server starts without them.
  There is also no `/dev/mem`, which is intended: nothing on this path
  should open it.
- **resolved at M4**: `DRM_IOCTL_SET_MASTER` / `DROP_MASTER` and the dumb
  buffer `MAP_DUMB` + `mmap` of `/dev/dri/card0` are exercised by the boot
  itself -- `Xorg :0 -retro` runs with the modesetting driver on top of them.

## 4. Validation milestones

| Milestone | Test |
|-----------|------|
| M1 | a test program installs an `SA_SIGINFO` handler and receives `si_code` |
| M2 | two processes share a page via `shm_open` + `MAP_SHARED` |
| M3 | `libdrm`: `drmModeGetResources()` returns the virtual connector -- **done** (`drmtest` PASS) |
| M3b | `xfonttest`: `xfonttest: N/N checks passed` (zlib, FreeType, libfontenc, libXfont2 linked and running) -- **done, 9/9** |
| M4 | `Xorg :0` starts and shows a gray background (modesetting, shadow fb) -- **done**: `Xorg :0 -retro` boots, gray root, socket `/tmp/.X11-unix/X0` created |
| M5 | a client connects through `/tmp/.X11-unix/X0` -- **done** (`xterm`, `xeyes`, `xdpyinfo`) |
| M6 | keyboard and mouse respond -- **done** |
| M7 | `xterm` or `xclock` shows a window -- **done** |
| M8 | MIT-SHM active (`xdpyinfo` lists `MIT-SHM`) -- **done** |
| M9 | `startx` brings up `Xorg` and the `xinitrc` clients -- **done** at boot (`startx.service`); still to check: started from a login shell, with a clean exit back to it |

## 5. After Xorg

- [x] C++ (phase 4.3) and Mesa with software rendering
- [x] a light window manager (`twm`)
- [x] dead keys, copy and paste (`xterm`, `xclip`)
- [ ] clipboard: keep the text when its window closes (a clipboard manager), share it with the QEMU host
- [ ] font files and a cursor theme (only the server's built-in fonts), `xrandr`, `xset`, `xev`, `xrdb`
- [x] GTK3's base: GLib (`make glib`) and its other dependencies (`make gtk-deps`: D-Bus, Fontconfig, HarfBuzz,
      Cairo, Pango...).  Optional; in the image once built.  Tests: `glibtest`, `gtkdeps-test`
- [x] GTK3 (`make gtk3`), X11 only, with the DejaVu fonts; optional too.  Try `gtk3-widget-factory`.  Test: `gtktest`
- [x] XFCE, first part: xfconf and its libraries, xfwm4 in place of twm (`make xfwm4`)
- [x] XFCE, second part: the panel, the menu, the settings and an icon theme (`make xfce`)
- [x] XFCE, third part: xfce4-terminal (VTE), Thunar, `xfdesktop`, Mousepad, Geany, Ristretto, the task manager (`make xfce-apps`)
- [ ] XFCE, the rest: `xfce4-session`, notifications, a trash that can be opened (GVfs)
- [ ] faster client start: `mmap` copies the whole file for every process, a page cache would load only the
      pages used and share them (Mesa's `libgallium` alone is 16.5 MB)
- [ ] a real GPU driver (virtio-gpu) to move off the firmware framebuffer, then DRI3 + `memfd` / PRIME
