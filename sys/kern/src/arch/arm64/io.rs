// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// QEMU virt exposes a 64 KiB PCI I/O window at 0x3eff0000. PCI I/O BARs
// assigned by arch/arm64/pci.rs are translated here to their MMIO backing,
// which lets the existing transitional virtio-net transport run unchanged.

use core::ptr::{read_volatile, write_volatile};

const PCI_IO_BASE: usize = 0x3eff_0000;

#[inline]
pub unsafe fn inb(p: u16) -> u8 {
    unsafe { read_volatile((PCI_IO_BASE + p as usize) as *const u8) }
}
#[inline]
pub unsafe fn inw(p: u16) -> u16 {
    unsafe { read_volatile((PCI_IO_BASE + p as usize) as *const u16) }
}
#[inline]
pub unsafe fn inl(p: u16) -> u32 {
    unsafe { read_volatile((PCI_IO_BASE + p as usize) as *const u32) }
}
#[inline]
pub unsafe fn outb(p: u16, v: u8) {
    unsafe { write_volatile((PCI_IO_BASE + p as usize) as *mut u8, v) }
}
#[inline]
pub unsafe fn outw(p: u16, v: u16) {
    unsafe { write_volatile((PCI_IO_BASE + p as usize) as *mut u16, v) }
}
#[inline]
pub unsafe fn outl(p: u16, v: u32) {
    unsafe { write_volatile((PCI_IO_BASE + p as usize) as *mut u32, v) }
}
#[inline]
pub fn io_wait() {}
