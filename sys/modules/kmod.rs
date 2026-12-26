// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// include/prismos/module.h for the modules written in Rust.  The structures
// and the functions are described there; keep the two in step.

#![allow(dead_code)]

use core::ffi::{c_char, c_int, c_long, c_void};

pub const ENOMEM: c_int = 12;
pub const ENODEV: c_int = 19;
pub const EIO: c_int = 5;
pub const EINVAL: c_int = 22;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct PciId {
    pub vendor: u16,
    pub device: u16,
}

#[repr(C)]
pub struct PciDev {
    pub vendor: u16,
    pub device: u16,
    pub class: u8,
    pub subclass: u8,
    pub progif: u8,
    pub revision: u8,
    pub bus: u8,
    pub slot: u8,
    pub func: u8,
    pub irq_line: u8,
}

#[repr(C)]
#[derive(Default)]
pub struct Bar {
    pub addr: u64,
    pub size: u64,
    pub flags: u32,
}

pub const BAR_IO: u32 = 1;
pub const PCI_IO: u16 = 1;
pub const PCI_MEM: u16 = 2;
pub const PCI_MASTER: u16 = 4;
pub const MSIX: u32 = 2;

#[repr(C)]
pub struct PciDriver {
    pub name: *const c_char,
    pub ids: *const PciId,
    pub probe: extern "C" fn(dev: *const PciDev, data: *mut *mut c_void) -> c_int,
    pub remove: extern "C" fn(dev: *const PciDev, data: *mut c_void),
}

// SAFETY: a table of constants.
unsafe impl Sync for PciDriver {}

#[repr(C)]
pub struct NetDev {
    pub name: *const c_char,
    pub data: *mut c_void,
    pub mac: [u8; 6],
    pub send: extern "C" fn(data: *mut c_void, frame: *const u8, len: usize) -> c_int,
    pub recv: extern "C" fn(data: *mut c_void, buf: *mut u8, cap: usize) -> c_long,
}

#[allow(clashing_extern_declarations)]
extern "C" {
    pub fn km_log(text: *const u8, len: usize);
    pub fn km_alloc(size: usize) -> *mut c_void;
    pub fn km_free(p: *mut c_void);
    pub fn km_dma_alloc(size: usize, bus: *mut u64) -> *mut c_void;
    pub fn km_dma_free(p: *mut c_void, size: usize);
    pub fn km_mmio_map(addr: u64, len: u64) -> *mut c_void;
    pub fn km_pci_read32(dev: *const PciDev, off: u8) -> u32;
    pub fn km_pci_write32(dev: *const PciDev, off: u8, v: u32);
    pub fn km_pci_enable(dev: *const PciDev, bits: u16);
    pub fn km_pci_bar(dev: *const PciDev, index: u32, out: *mut Bar) -> c_int;
    pub fn km_pci_register(drv: *const PciDriver) -> c_int;
    pub fn km_pci_unregister(drv: *const PciDriver);
    pub fn km_net_register(nd: *const NetDev) -> c_int;
    pub fn km_net_unregister(nd: *const NetDev);
    pub fn km_net_rx(nd: *const NetDev);
    pub fn km_irq_request(
        dev: *const PciDev,
        kind: u32,
        index: u32,
        handler: extern "C" fn(data: *mut c_void),
        data: *mut c_void,
    ) -> c_int;
    pub fn km_irq_free(dev: *const PciDev, index: u32);
    pub fn km_now_us() -> u64;
    pub fn km_udelay(us: u32);
    pub fn km_msleep(ms: u32);
    pub fn km_panic(text: *const u8, len: usize) -> !;
}

/// A line of text on the stack, for `log!`; what does not fit is cut.
pub struct Line {
    buf: [u8; 256],
    len: usize,
}

impl Line {
    pub fn new() -> Line {
        Line { buf: [0; 256], len: 0 }
    }

    pub fn bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

impl core::fmt::Write for Line {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let n = s.len().min(self.buf.len() - self.len);
        self.buf[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}

pub fn log(args: core::fmt::Arguments) {
    let mut l = Line::new();
    let _ = core::fmt::write(&mut l, args);
    // SAFETY: the pointer and the length of one slice.
    unsafe { km_log(l.bytes().as_ptr(), l.bytes().len()) }
}

/// `"key=value\0"` in `.modinfo`.
#[macro_export]
macro_rules! modinfo {
    ($($text:literal),* $(,)?) => {$(
        const _: () = {
            #[used]
            #[link_section = ".modinfo"]
            static INFO: [u8; $text.len() + 1] = {
                let mut out = [0; $text.len() + 1];
                let mut i = 0;
                while i < $text.len() {
                    out[i] = $text.as_bytes()[i];
                    i += 1;
                }
                out
            };
        };
    )*};
}

/// `pci=vvvv:dddd` for the entry of a driver's table.
pub const fn pci_alias(id: PciId) -> [u8; 14] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = *b"pci=0000:0000\0";
    let mut i = 0;
    while i < 4 {
        out[4 + i] = HEX[(id.vendor >> (12 - 4 * i)) as usize & 15];
        out[9 + i] = HEX[(id.device >> (12 - 4 * i)) as usize & 15];
        i += 1;
    }
    out
}
