# rootfs/ -- the editable part of the root file system

Everything under this directory is copied verbatim into the image's root
(`/`) by `make root`, before the packages are installed on top of it.  It
holds the files you edit by hand: `/etc/passwd`, `/etc/profile`, `/etc/rc.d/`
(the legacy start-up scripts `rc-compat.service` still runs), ...

- Add a file here and the next `make` puts it in the image, at the same path.
- Scripts start with `#!/bin/sh` and need the executable bit (`chmod +x`).
- The boot is serviced's (usr/pkg/serviced): the kernel starts /sbin/init
  (pkg/init), which execs /usr/bin/serviced as pid 1; it mounts `/proc` and
  `/tmp` itself, loads the units of `/usr/lib/serviced/system` and boots
  default.target (= multi-user.target).  The old `/etc/rc.d/S??name`
  scripts run once through `rc-compat.service`, in name order, until a
  unit replaces each of them; `service -e` lists the enabled services.
- Directories that must exist but stay empty (`/dev`, `/proc`, `/tmp`) and
  the usr-merge symlinks are created by the Makefile, not stored here.
- Compiled programs do not belong here: they are packages (`pkg/`), built
  and installed by `./prism`.

## Keyboard

The kernel boots with the `us` keymap.  `/etc/rc.d/S10keymap` loads
`/usr/share/keymaps/$(cat /etc/keymap).bkmap` with BusyBox `loadkmap`: write
`fr` in `/etc/keymap` for AZERTY.  `dumpkmap > file` saves the current map,
`kbd_mode`, `showkey` and the kernel shell command `kbd` inspect it.  The built-in maps are
regenerated with `tools/mkkmap.rs`; the decoder is tested on the host with
`tests/keymap_host.rs`.
