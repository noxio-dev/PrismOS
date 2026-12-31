# PrismOS

A small experimental x86-64 operating system, written from scratch.

## What is PrismOS

PrismOS is a UNIX-like operating system built from the ground up:

- **Boot**: a FreeBSD-style loader for both **BIOS and UEFI**, whose logic is
  written in **C/Lua**, loading the kernel from an ext4 root partition.
- **Kernel**: written in **Rust** (`no_std`), with its own memory manager, a
  preemptive priority scheduler, SMP, ring 3 processes (`fork`, `execve`,
  signals, pipes), a VFS with tmpfs and journaled ext4 (read/write, crash
  recovery, commits grouped for up to one second) and inotify.
- **Network**: IPv4 and IPv6, TCP, UDP, DHCP and DNS over virtio-net, Intel e1000 or Realtek r8169, with
  `curl`, `git` and HTTPS.
- **Desktop**: Xorg with evdev input and Mesa (software GLX), started at boot
  with XFCE on xfwm4 (or twm): panel, menu, settings and desktop icons, plus
  xfce4-terminal, Thunar (files), Geany (code), Mousepad (text), Ristretto
  (pictures) and a task manager.
- **Userspace**: a POSIX-flavoured ABI (Linux-shaped syscalls) with a port of
  [mlibc](https://github.com/managarm/mlibc), a cross toolchain
  (`x86_64-prismos`: binutils + gcc) and dynamic linking (`ld.so`, `libc.so`).

## Goal

Make PrismOS a **usable, self-hosting UNIX**: a system you can boot, log into,
and work on with a real shell and real software (BusyBox, bash, a native
toolchain and Python already run on it), until PrismOS can build PrismOS
itself.

## Status

| Phase | Topic | State |
|-------|-------|-------|
| 1 | Kernel foundations (heap, ACPI/APIC, PCI/AHCI, VFS + ext4, SMP bring-up) | done |
| 2 | Ring 3 and processes (scheduler, ELF loader, fork, signals, pipes) | done |
| 3.1 – 3.4 | POSIX userspace (syscalls, mlibc, init/TTY/procfs, BusyBox + ash) | done |
| 3.5 | Precise time, randomness, users and permissions | done |
| 4.1 | Cross binutils in the image (`ar`, `ranlib`, `nm`, `objdump`, `strip`) | done |
| 4.2 | Threads (clone, futex, TLS, thread lifecycle) | done |
| 4.3 | C++: libstdc++ with threads, shared libgcc, `cxxtest` (iostream, exceptions, `std::thread`) | done |
| 4.4 | building userspace with the PrismOS toolchain: `make`, coreutils, diffutils, findutils, pkg-config (everything in `/usr/bin`) | done |
| 4.5 | dev image (the sysroot embedded in the boot image: `make dev`) | done |
| 5.1 | native binutils: `as` and `ld` run on PrismOS and assemble / link a program (`make selfhosttest`, `make devtest`) | done |
| 5.2 | native gcc (`gcc`, `g++`, `cc1`, `cc1plus`) compiling and running C and C++ on PrismOS | done |
| 5.3 – 5.6 | Self-hosting: build tools, userspace and kernel rebuilt natively, full bootstrap (`make bootstraptest`); `rustdoc` is not ported | done |
| 6.1 – 6.3 | Virtual memory: VMAs, lazy allocation, demand paging, per-process memory accounting | done |
| 6.4 – 6.7 | Swap partition, page reclaim, OOM killer, in-kernel tests | done |
| – | Network: TCP/IP (IPv4, IPv6), DHCP, DNS, sockets, curl with HTTPS | done |
| – | git: commits, merges, submodules, clones over HTTPS (`make git`, `make gittest`) | done |
| – | Xorg desktop: DRM/KMS, evdev, twm, xterm, glxgears, keyboard layouts (`setxkbmap`) | done |
| – | XFCE desktop: GTK3, xfwm4, panel, menu, settings (`make xfce`) | done |
| – | Package manager: `prkg` installs `.prkg` files, from a file or a directory of packages ([docs](docs/PRKG.md), `make prkgtest`) | host tests pass, and on PrismOS (`make selfprkgtest`) with packages compiled there; no network |
| – | Desktop programs: desktop icons, terminal, file manager, code and text editors, task manager, picture viewer (`make xfce-apps`) | done |
| – | XFCE, the rest: session manager, notifications, a trash that can be opened | todo |
| – | Loadable kernel modules, network drivers loaded for the card present: virtio-net, Intel e1000, Realtek r8169 ([docs/MODULES.md](docs/MODULES.md), `make moduletest`) | done |
| – | More drivers as modules: Realtek network cards, GPU | todo |
| – | Fast start: kernel boot in about 0.1 s, Xorg in about 0.3 s (QEMU/KVM) | done |

The detailed checklist, with the notes behind every step, lives in
[docs/ROADMAP.md](docs/ROADMAP.md).

## Build and run

```sh
make              # build build/prismos.img
make run          # boot it in QEMU (BIOS)
make run-kvm      # boot it in QEMU/KVM (BIOS)
make run-uefi     # boot it in QEMU with OVMF
make run-uefi-kvm # boot it in QEMU/KVM with OVMF
make test         # automated boot tests
make nettest      # host-side tests of the network protocol core
```

The XFCE desktop is optional, and goes into the image once it is built:

```sh
make xfce-apps    # GTK3, XFCE and its programs (slow the first time)
make              # put them in the image
make dev          # the same image with the native gcc and headers
make run-dev-kvm  # boot that one in QEMU/KVM
```

On Wayland the run targets use QEMU's SDL display: its GTK backend cannot
confine a grabbed pointer, so the host cursor can leave the window even after
Ctrl+Alt+G.  Override the backend with `QEMU_DISPLAY=gtk`, `sdl` or `none`.

Host-side tests that need no QEMU: `make fstest` (VFS + ext4 checked with
`e2fsck`, power cuts included), `make inotifytest`, `make bintest` (binutils port) and `make busyboxtest` (BusyBox port).

## License

GPL-3.0-or-later -- see [LICENSE](LICENSE). Lua is MIT licensed, see
`contrib/lua/COPYRIGHT`. The framebuffer font is public domain.