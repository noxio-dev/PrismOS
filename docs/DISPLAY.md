# Boot-time KMS (loader display layer)

The loader now does what a DRM/KMS driver does, at loader scale, *before* the
kernel runs: it finds the display, reads the monitor's EDID, lists the modes
the firmware can drive, ranks them with a configurable policy, sets the best
one, and hands the kernel the whole picture instead of one frozen framebuffer.
The kernel's own DRM (`prismfb`, `/dev/dri/card0`) keeps working unchanged: it
still gets `bootinfo.fb`, and can additionally read the mode list and the EDID.

The configuration is modelled on OpenCore's `UEFI/Output` section, spelled as
`loader.conf` variables.

| OpenCore                         | PrismOS                                   |
|----------------------------------|-------------------------------------------|
| `Resolution` (`Max`, `WxH`)      | `kms_resolution`                          |
| (cap of "Max" in practice)       | `kms_max`                                 |
| `ReconnectGraphicsOnConnect`     | `kms_quirks="reconnect"`                  |
| `ClearScreenOnModeSwitch`        | `kms_quirks="clear"`                      |
| GOP selection (`GopPassThrough`) | `kms_gop`                                 |
| EDID override (`CustomEDID`)     | `kms_edid=/path/to/edid.bin`              |

## Configuration (`/boot/loader.conf`)

```
kms_resolution="auto"      # see below
kms_max="1920x1080"        # the cap used by "auto"
kms_edid="auto"            # auto | off | /boot/edid/monitor.bin
kms_gop="console"          # UEFI: console | first | largest | N
kms_quirks=""              # UEFI: reconnect,clear
```

`kms_resolution`:

| value    | meaning |
|----------|---------|
| `auto`   | **BIOS**: the largest 32 bpp mode within `kms_max`, else the smallest above it (exactly what `vbe_mode="auto"` always did). **UEFI**: keep the mode the firmware chose. |
| `keep`   | the firmware's current mode, then like `auto` |
| `native` | the monitor's preferred mode (first EDID detailed timing), then like `auto` |
| `max`    | the largest mode, no cap |
| `min`    | the smallest usable mode (never below 640x400) |
| `WxH`    | that mode (`1280x1024`, `@32` accepted); if the firmware does not have it, like `auto`, and the hand-off says so (`PRISM_DISP_FALLBACK`) |
| `off`    | no framebuffer for the kernel (BIOS: VGA text 80x25; UEFI: none) |

`vbe_mode` is still read on **BIOS** boots when `kms_resolution` is not set
(it never applied to UEFI, and still does not).

If the first choice cannot be set, the loader tries the next three candidates,
then gives up on the framebuffer. A bad value is reported on the console and
replaced by the default; it never stops the boot.

### EDID

`kms_edid="auto"` reads the monitor's EDID (UEFI: `EFI_EDID_ACTIVE_PROTOCOL`,
then `EFI_EDID_DISCOVERED_PROTOCOL`; BIOS: VBE/DDC, INT 10h `4F15h`). Only a
base block with a good header and checksum is trusted. `native` needs it.
A monitor with a missing or wrong EDID can be fixed with a dump:
`kms_edid="/boot/edid/monitor.bin"` (a bad or unreadable file is reported and
the monitor's own EDID is used instead). `off` ignores the EDID altogether.

### UEFI quirks

* `reconnect`: connect every controller before looking for GOPs, for firmware
  that only brings the GPU up on demand.
* `clear`: zero the framebuffer after a mode switch, for GPUs that leave
  garbage behind.
* `kms_gop`: which GOP is the display when there are several (`console` = the
  one the firmware console uses, as before; `largest` = the biggest
  framebuffer; a number = its position in the firmware's list).

## At the loader prompt and in the menu

```
OK kms                  driver, policy, mode in use, monitor, what will boot
OK kms modes            every mode: * in use now, N the monitor's preferred one
OK kms plan [res]       the candidates the loader would try, best first
OK kms set 1280x1024    validate and set kms_resolution
OK kms probe            re-enumerate the modes
```

The boot menu has a **Display** item (key `4`) that cycles
`auto -> native -> each resolution (largest first) -> off`. Nothing is probed
until it is used. The menu keys after it moved by one (Memory map is 5,
prompt 6, Reboot 7, Shutdown 8).

From Lua: `loader.kms([refresh])` returns `{driver, policy, kind, current,
native, modes = {...}, edid = {...}}` (1-based indices) or `nil`;
`loader.kms_plan([spec])` returns the ordered candidates and the policy used.

## The graphical loader screen

Before the text menu, the loader shows a **graphical screen**: for now a dark
background and a mouse pointer, the first brick of a pseudo-GUI. It uses the
boot KMS for its mode (same policy as the kernel's: `kms_resolution`,
`kms_max`, `kms_edid`, `kms_gop`...), but sets it **immediately**
(`plat_gfx_enter`) instead of at the point of no return. The pointer is the
unified input layer's, switched to a pixel space (`input_pointer_space`), one
pointer unit per pixel. **Esc** puts the console back in text (`plat_gfx_leave`)
and the text menu carries on, with its autoboot countdown.

* `loader_gfx="NO"` in `/boot/loader.conf` skips it; `beastie_disable="YES"`
  never reaches it.
* It is skipped, with a line on the console, when there is no pointer, no
  display, or `kms_resolution="off"`.
* BIOS: the VBE mode is set with `4F02h`, the pointer is drawn straight on the
  linear framebuffer (the loader's 0-4 GiB identity map covers it). UEFI:
  `auto` keeps the firmware's GOP mode, so nothing is switched; another
  resolution is set now and the firmware's mode is put back on leaving.
* UEFI pointer: every pointer the firmware has (the console's, each device's,
  relative or absolute) is polled and drivers are connected when needed.  When
  no *device* has one the loader drives the PS/2 mouse itself, as in BIOS:
  OVMF (QEMU) has no mouse driver at all, PS/2 or USB, so without this the
  console's pointer would report nothing for ever.  The `gfx: pointer screen
  (...)` line says which one is in use.
* `loader_gfx_debug="YES"` draws marks on the screen (blinking square: the loop
  and the drawing are alive; yellow bar: input events; blue bar: pointer moves).
* The boot KMS is not involved: `kms_setup` probes and commits again at boot
  time, as before.
* Code: `boot/loader/gfx.c` (pure: clipped fills, software pointer with the
  pixels under it saved, `make gfxtest`), `boot/loader/gfx_screen.c` (the
  screen), `loader.gfx_screen()` in Lua, called from `boot/lua/loader.lua`.

## Hand-off to the kernel

`include/prism/boot.h` (mirrored in `sys/kern/src/boot.rs`):

* `PRISM_FLAG_DISPLAY` is set when the KMS layer ran, and `bootinfo.display`
  (a `struct prism_display`, appended after `fb`) is valid.
* `display.modes_phys` / `mode_count`: every 32 bpp framebuffer mode the
  firmware offered, with `PRISM_DMODE_CURRENT` and `PRISM_DMODE_NATIVE` marks.
* `display.edid_phys` / `edid_size`: the EDID (or the override).
* `display.flags`: `EDID_VALID`, `EDID_OVERRIDE`, `MODESET` (the loader changed
  the mode), `FALLBACK` (the request could not be honoured).
* `bootinfo.fb` stays the authority for the framebuffer in use.

The table and the EDID live in loader memory (`PRISM_MEM_LOADER`): copy what
you need before reclaiming it. In Rust, `BootInfo::display()` returns `None`
for a loader that predates this (`BootInfo::from_ptr` is unchanged and does not
require the tail), and `Display::modes()`, `current_mode()`, `native_mode()`
and `edid()` give safe views.

The kernel does not consume the mode list yet: its DRM connector still
advertises the single framebuffer mode. Feeding `display().modes()` and the
EDID to the connector is the natural next step.

## How it is built

* `boot/loader/kms_core.c`: pure policy (resolution syntax, ranking, EDID
  decoding, quirks), no firmware access.
* `boot/loader/kms.c`: configuration, probing, the hand-off.
* `boot/efi/gop.c`: UEFI backend. `boot/bios/bios.c`: VBE backend; the actual
  mode switch happens at the point of no return (`plat_exit`), because the menu
  needs VGA text until then, and falls back to the next candidate if the BIOS
  refuses.
* `make kmstest`: host tests (no QEMU), the C code under ASan + UBSan against
  a fake firmware, and the Rust mirror against the C layout.
