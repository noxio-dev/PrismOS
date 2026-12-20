// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// PCI configuration-space access.  Every port provides this module with the
// same names (see arch/README.md); hw/pci.rs does the enumeration on top.
//
//   cfg_read32 / cfg_write32 (bus, dev, func, off)   dword accessors
//
// x86-64: the legacy configuration mechanism #1 (ports 0xCF8 / 0xCFC).  A
// port with a memory-mapped (ECAM) config window implements the same two
// functions over it.

use super::io::{inl, outl};

const CONFIG_ADDR: u16 = 0xCF8;
const CONFIG_DATA: u16 = 0xCFC;

fn addr(bus: u8, dev: u8, func: u8, off: u8) -> u32 {
    0x8000_0000 | (bus as u32) << 16 | (dev as u32) << 11 | (func as u32) << 8 | (off as u32 & 0xFC)
}

pub fn cfg_read32(bus: u8, dev: u8, func: u8, off: u8) -> u32 {
    let _g = super::irq::IrqGuard::new();
    // SAFETY: standard configuration mechanism #1.
    unsafe {
        outl(CONFIG_ADDR, addr(bus, dev, func, off));
        inl(CONFIG_DATA)
    }
}

pub fn cfg_write32(bus: u8, dev: u8, func: u8, off: u8, val: u32) {
    let _g = super::irq::IrqGuard::new();
    // SAFETY: as above.
    unsafe {
        outl(CONFIG_ADDR, addr(bus, dev, func, off));
        outl(CONFIG_DATA, val);
    }
}
