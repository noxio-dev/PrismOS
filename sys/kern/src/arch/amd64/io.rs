// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// x86 port I/O primitives shared by the legacy device drivers (PS/2, 8042,
// 8259, PIT, RTC, 16550 UART, PCI configuration mechanism #1), plus the
// model-specific register accessors.  x86 only: other architectures have no
// I/O port space and no MSRs.  (Interrupt masking is in irq.rs.)

use core::arch::asm;

#[inline]
pub unsafe fn inb(port: u16) -> u8 {
    let v: u8;
    asm!("in al, dx", out("al") v, in("dx") port, options(nomem, nostack, preserves_flags));
    v
}

#[inline]
pub unsafe fn outb(port: u16, val: u8) {
    asm!("out dx, al", in("dx") port, in("al") val, options(nomem, nostack, preserves_flags));
}

#[inline]
#[allow(dead_code)]
pub unsafe fn inw(port: u16) -> u16 {
    let v: u16;
    asm!("in ax, dx", out("ax") v, in("dx") port, options(nomem, nostack, preserves_flags));
    v
}

#[inline]
#[allow(dead_code)]
pub unsafe fn outw(port: u16, val: u16) {
    asm!("out dx, ax", in("dx") port, in("ax") val, options(nomem, nostack, preserves_flags));
}

#[inline]
#[allow(dead_code)]
pub unsafe fn inl(port: u16) -> u32 {
    let v: u32;
    asm!("in eax, dx", out("eax") v, in("dx") port, options(nomem, nostack, preserves_flags));
    v
}

#[inline]
#[allow(dead_code)]
pub unsafe fn outl(port: u16, val: u32) {
    asm!("out dx, eax", in("dx") port, in("eax") val, options(nomem, nostack, preserves_flags));
}

/// Small delay (~1 us) used to give slow legacy devices time to breathe
/// between back-to-back commands to the same port.
#[inline]
pub fn io_wait() {
    // SAFETY: a write to the unused port 0x80 (POST diagnostic) takes about
    // 1 us on classic hardware, which is exactly the point.
    unsafe { outb(0x80, 0) };
}

// ------------------------------------------------------------------- MSRs

/// Read a model-specific register.
///
/// # Safety
/// `msr` must exist on this CPU, otherwise the read raises #GP.
#[inline]
pub unsafe fn rdmsr(msr: u32) -> u64 {
    let (lo, hi): (u32, u32);
    asm!("rdmsr", in("ecx") msr, out("eax") lo, out("edx") hi, options(nomem, nostack, preserves_flags));
    ((hi as u64) << 32) | lo as u64
}

/// Write a model-specific register.  No `nomem`: some MSRs (EFER, APIC base)
/// change how memory is accessed, so the compiler must not reorder around it.
///
/// # Safety
/// `msr` must exist and `val` must be valid for it, otherwise #GP.
#[inline]
pub unsafe fn wrmsr(msr: u32, val: u64) {
    asm!("wrmsr", in("ecx") msr, in("eax") val as u32, in("edx") (val >> 32) as u32,
         options(nostack, preserves_flags));
}
