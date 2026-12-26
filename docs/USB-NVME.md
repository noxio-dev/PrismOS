# NVMe and USB (xHCI)

Drivers: `sys/kern/src/hw/{nvme,xhci,usbhid,usbmsc,disk,hal}.rs`.

* **NVMe** -- polling, one admin + one I/O queue, 4 KiB-page controllers,
  read / write / flush, transfers up to MDTS (<= 128 KiB per command).
* **xHCI** -- BIOS handoff, reset, command/event/transfer rings, root-port
  enumeration (no hubs yet), HID boot keyboard (interrupt IN, auto-repeat),
  mass storage (Bulk-Only / SCSI, LUN 0). Hot plug is manual: `usb rescan`.
* **Disk registry** (`disk.rs`): SATA, then NVMe, then USB, all as 512-byte
  sector `BlockDev`s; 4 KiB-block devices are adapted (read-modify-write).
  The loader passes the UUID of the ext4 volume it read the kernel from
  (`struct prism_root`, `sys/include/prism/boot.h`) and `fsys` mounts that one on
  "/", or nothing when no disk has it: another Linux next to PrismOS is never
  touched. Without a UUID (kernel on a FAT volume) "/" is the first volume with a
  `/boot/loader.conf` or `/boot/kernel/kernel`. Swap comes from the same disk only.
  `make roottest` checks it.
* **EHCI / OHCI / UHCI** (`usbhc.rs` + `ehci.rs`, `ohci.rs`, `uhci.rs`) -- polling,
  root ports only: HID boot keyboard and Bulk-Only mass storage. EHCI hands
  low/full speed devices to the OHCI/UHCI companions. Only exercised against
  software models (`tests/hw_host`: `uhci`, `ohci`, `ehci`), not real hardware yet.
* Enumeration uses short timeouts (0.6-1 s) and a busy-poll window before `hlt`,
  so a dead port no longer stalls boot for seconds.
* Command line: `nvme=off`, `xhci=off`, `usb=off`, `ehci=off`, `ohci=off`, `uhci=off`,
  `usbwait=<ms>` (how long to wait for a slow USB device before mounting "/":
  500 when an internal disk holds the system, 6000 when none does, no wait
  without a USB controller). Boot timings: `bootprof`. Shell: `disks`, `usb`, `usb rescan`.

QEMU:

    -drive file=disk.img,if=none,id=nv,format=raw -device nvme,drive=nv,serial=prism0
    -device qemu-xhci -device usb-kbd
    -drive file=stick.img,if=none,id=us,format=raw -device usb-storage,drive=us

Host tests (software models of the controllers, real driver sources):

    cd tests/hw_host && for s in nvme512 nvme4k usb32 usb64; do cargo run -q -- $s; done

Not covered: USB hubs, multi-LUN, UAS, isochronous, interrupts (MSI-X),
multiple NVMe I/O queues, NVMe namespaces with metadata.
