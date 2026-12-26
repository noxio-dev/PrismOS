// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Portable hardware drivers: PCI, AHCI, NVMe, USB (xHCI/EHCI/OHCI/UHCI),
// the keyboard engine, the disk registry, and what modules plug into: the
// network card (netdev) and the PCI drivers (driver).  What is specific to
// a platform -- interrupt controllers, timers, the boot UART, the real-time
// clock, firmware tables, SMP bring-up -- is in arch/<arch>/.

pub mod ahci;
pub mod blk;
pub mod disk;
pub mod driver;
pub mod ehci;
pub mod hal;
pub mod kbd;
pub mod keymap;
pub mod msi;
pub mod netdev;
pub mod nvme;
pub mod ohci;
pub mod pci;
pub mod tick;
pub mod uhci;
pub mod usbhc;
pub mod usbhid;
pub mod usbmsc;
pub mod xhci;
