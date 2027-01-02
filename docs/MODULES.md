# Kernel modules

A driver does not have to be in the kernel: it can be a file, `<name>.kmod`,
loaded into the running kernel and taken out again.  The network cards work this
way.  AHCI, NVMe, USB and ext4 stay built in, the disk must be readable before a
module can be.

```
lsmod                    what is loaded, with the devices each one drives
modinfo e1000            what a module says about itself
modprobe e1000           load it from /lib/modules/<version>; -r unloads it
insmod ./mine.kmod       load a file
rmmod mine
dmesg                    the kernel log: why a module was refused
```

Loading and unloading are for root.  At boot, `kmod-load.service` runs
`kmod auto`: each module lists the PCI ids it is for, and those with a device in
`/proc/pci` are loaded.  `/etc/modules` names others to load, one a line;
`blacklist NAME` in `/etc/modprobe.conf` keeps one from being loaded by itself.

| Module | Source | Cards |
|---|---|---|
| `virtio_net` | Rust | virtio-net with its legacy interface (QEMU, `disable-modern=on`) |
| `e1000` | C | Intel 8254x and 82574L (QEMU's `e1000`, `e1000-82545em`, `e1000e`) |
| `r8169` | C | Realtek RTL8111 / RTL8168 and the 8139C+ (QEMU's `rtl8139`) |
| `hello` | C | none: the example |

## Writing one

```c
#include <prismos/module.h>

KM_MODULE("mine", "GPL-3.0-or-later", "what it does");

int km_init(void) { km_printf("mine: here"); return 0; }
void km_exit(void) { }
```

`sys/modules/include/prismos/module.h` is the whole interface, with its comments:
log, memory, DMA, device registers, time, PCI drivers, interrupts and network
cards.  It is a
C interface, so the language does not matter; `sys/modules/kmod.rs` is the same
thing for Rust.  Nothing else of the kernel can be named by a module.

* In the tree: a directory in `sys/modules/`, its name in `MODULES_C` or
  `MODULES_RUST` in `mk/modules.mk`, then `make modules`.
* On PrismOS, where the header is installed in `/usr/include/prismos`:

  ```sh
  gcc -O2 -ffreestanding -fno-pic -fno-pie -mcmodel=kernel -mno-red-zone \
      -mgeneral-regs-only -fno-stack-protector -fno-asynchronous-unwind-tables \
      -c mine.c -o mine.kmod
  ```

`km_init` returns 0, or a negative errno and the module is dropped.  A module
without `km_exit` cannot be unloaded.  `km_exit` gives back what the module took;
a PCI driver or network card it forgets is taken back by the kernel, with a line
in the log, but memory it forgets is lost.

`KM_ABI` (in the header, and `abi=` in the file) changes when old modules would
break; the kernel refuses any other value.  It is not tied to the kernel version.

### Interrupts

`km_irq_request(dev, KM_MSI, 0, handler, data)`, or `KM_MSIX` with the entry of
the device's table, gives a device's message a CPU vector of its own; 32 are
there to take.  When it fails, the driver goes on by polling.  The handler may
interrupt anything, so it only reads and writes registers and, for a network
card, calls `km_net_rx`: the kernel then wakes the processes that wait on a
socket, and one of them, or the idle loop, calls the driver's `recv`.

`km_irq_free` ends it; the kernel does so itself for a device whose driver goes
away.  `/proc/interrupts` counts them:

```
 49:        176  MSI      00:04.0  ahci
 64:       8163  MSI-X 0  00:03.0  virtio_net
```

## How it works

* `sys/kern/src/kmod/elf_core.rs` links the object: x86-64 `ET_REL`, relocations
  64, 32, 32S, PC32, PLT32, PC64 and GOTPCREL.  Every offset is checked.  It has
  no kernel dependency and is tested on the host, damaged files included.
* `kmod/mod.rs` maps it at `0xFFFFFFFFB0000000` (64 MiB), code read-only and
  executable, constants read-only, data not executable, and an unmapped page
  after each module.  It has `init_module` (170), `delete_module` (171) and
  `/proc/modules`.
* `hw/msi.rs` hands out the vectors (0x40 to 0x5F) and programs the devices.
* `kmod/api.rs` holds the functions of the header and the export table.
* `hw/driver.rs` matches PCI drivers with devices; storage and USB controllers,
  driven by the kernel itself, are never offered.  `hw/netdev.rs` is the network
  card, whatever its driver.
* A fault or a panic names the module: `[e1000+0x1c4]`.

Module code runs in ring 0.  The checks above catch broken files, not hostile
ones: a module can do anything the kernel can.

## Limits

* `r8169` does not work yet on the one real RTL8168H it met (`docs/ROADMAP.md`).
  QEMU has none: the rings are checked on its 8139C+, the rest against a software
  8168H (`make r8169test`).
* What QEMU does not show: a real bridge stops the DMA of the devices behind it
  until its own bus master bit is set. `km_pci_enable` sets it on the way up.
  `make latelinktest` has a card behind one, its cable plugged after the boot.
* `report` in `struct km_netdev` is optional: when no DHCP server answers, the
  kernel calls it so that the driver logs its counters and state.
* One network interface: a second card is refused with `EBUSY`.
* Interrupts are MSI and MSI-X only.  A device that has just the old interrupt
  pin (QEMU's `e1000`, Intel's cards before PCI Express) is polled: which line
  the pin is wired to is written in ACPI byte code, which nothing reads yet.
* All interrupts go to the boot CPU, the one that runs the scheduler.
* No module depends on another, and there are no parameters.
* arm64 has no loader (`ENOSYS`); it has `virtio_net` compiled in, as x86-64 does
  with `CONFIG_VIRTIO_NET=y`.
* The rescue shell (`init=kshell`) loads nothing, so it has no network without
  that option.
* A network driver can be unloaded in use: its address goes away with it, open
  connections then find no route.

## Tests

`make moduletest`: the linker on the host, the Realtek driver on a software
card, then six machines in QEMU, one for two of the host's CPUs at a time.  Five
cards each go through DHCP, an 8 MiB transfer, their interrupts, the delay of a small request, unloading, 20 reload cycles
with the free memory compared, unloading under load, and the refusals (not root,
damaged file, unknown symbol, other ABI, loaded twice).  The sixth takes a module
that crashes.  `ONLINE=1` adds an HTTPS download.
