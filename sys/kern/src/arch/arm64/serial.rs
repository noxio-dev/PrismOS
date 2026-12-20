// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Boot UART, arm64: the PL011 of QEMU `virt` at 0x0900_0000 (MMU off /
// identity-mapped, so the physical address is usable as is).  The base will
// come from the device tree once the DTB is parsed.

use core::ptr::{read_volatile, write_volatile};

#[inline]
fn uart_base() -> usize { crate::arch::boot::uart_base() }

const DR: usize = 0x00; // data
const FR: usize = 0x18; // flags
const CR: usize = 0x30; // control
const LCRH: usize = 0x2c; // line control
const IMSC: usize = 0x38; // interrupt mask
const ICR: usize = 0x44; // interrupt clear

const FR_RXFE: u32 = 1 << 4; // receive FIFO empty
const FR_TXFF: u32 = 1 << 5; // transmit FIFO full

#[inline]
unsafe fn rd(off: usize) -> u32 {
    read_volatile((uart_base() + off) as *const u32)
}

#[inline]
unsafe fn wr(off: usize, v: u32) {
    write_volatile((uart_base() + off) as *mut u32, v)
}

/// 8N1, FIFOs on, TX + RX enabled, RX interrupt unmasked.  QEMU ignores the
/// baud divisors, so they are left alone.
pub fn init() {
    // SAFETY: fixed MMIO block of the `virt` machine.
    unsafe {
        wr(CR, 0);
        wr(ICR, 0x7ff);
        wr(LCRH, 0x70); // WLEN = 8 bits, FEN
        // RX is polled until the GIC interrupt path is installed.
        wr(IMSC, 0);
        wr(CR, 0x301); // UARTEN | TXE | RXE
    }
}

/// Is there a UART at all?  Always on `virt`.
pub fn present() -> bool {
    true
}

pub fn write_byte(b: u8) {
    // SAFETY: fixed MMIO block of the `virt` machine.
    unsafe {
        while rd(FR) & FR_TXFF != 0 {}
        wr(DR, b as u32);
    }
}

/// Is a received byte waiting?
pub fn has_byte() -> bool {
    // SAFETY: fixed MMIO block of the `virt` machine.
    unsafe { rd(FR) & FR_RXFE == 0 }
}

/// Take one received byte, if any.
pub fn pop_rx() -> Option<u8> {
    if has_byte() {
        // SAFETY: fixed MMIO block; a byte is pending.
        Some(unsafe { rd(DR) } as u8)
    } else {
        None
    }
}

/// UART interrupt: acknowledge it (bytes stay in the FIFO for `pop_rx`).
pub fn on_irq() {
    // SAFETY: fixed MMIO block of the `virt` machine.
    unsafe { wr(ICR, 0x7ff) };
}
