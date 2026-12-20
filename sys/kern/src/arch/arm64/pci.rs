// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// PCIe ECAM for QEMU's `virt` machine. QEMU's default PCIe host bridge
// exposes a 256 MiB ECAM window at 0x40_1000_0000. The full window spans
// buses 0..=255, with one MiB per bus.

use core::ptr::{read_volatile, write_volatile};

const ECAM_BASE: u64 = 0x40_1000_0000;

#[inline]
fn address(bus: u8, dev: u8, func: u8, off: u8) -> u64 {
    ECAM_BASE + ((bus as u64) << 20) + ((dev as u64) << 15)
        + ((func as u64) << 12) + ((off as u64) & !3)
}

pub fn cfg_read32(bus: u8, dev: u8, func: u8, off: u8) -> u32 {
    // SAFETY: address() selects an aligned dword in QEMU virt's ECAM window.
    unsafe { read_volatile(address(bus, dev, func, off) as *const u32) }
}

pub fn cfg_write32(bus: u8, dev: u8, func: u8, off: u8, value: u32) {
    // SAFETY: address() selects an aligned dword in QEMU virt's ECAM window.
    unsafe { write_volatile(address(bus, dev, func, off) as *mut u32, value) }
}
