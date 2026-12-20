// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Portable hardware drivers: PCI, AHCI, NVMe, USB (xHCI/EHCI/OHCI/UHCI),
// virtio-net, the keyboard engine and the disk registry.  What is specific to
// a platform -- interrupt controllers, timers, the boot UART, the real-time
// clock, firmware tables, SMP bring-up -- is in arch/<arch>/.

pub mod ahci;
pub mod blk;
pub mod disk;
pub mod ehci;
pub mod hal;
pub mod kbd;
pub mod keymap;
pub mod nvme;
pub mod ohci;
pub mod pci;
pub mod tick;
pub mod uhci;
pub mod usbhc;
pub mod usbhid;
pub mod usbmsc;
pub mod virtio_net;
pub mod xhci;
