// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Interrupt masking, arm64.  Same names and semantics as arch/amd64/irq.rs
// (see arch/README.md).  The state is the PSTATE.I bit read through DAIF,
// `msr daifset/daifclr` to change it, `wfi` to sleep.
//
// `wait` is atomic the AArch64 way: `wfi` wakes on a *pending* interrupt even
// while it is masked, so sleep first and unmask afterwards -- the wake-up can
// not slip between the two.

use core::arch::{asm, global_asm};
use core::sync::atomic::{AtomicU8, Ordering};

/// Saved interrupt state, as returned by [`save_disable`] (the DAIF value).
pub type IrqFlags = u64;

/// DAIF.I
const DAIF_I: u64 = 1 << 7;

#[inline]
#[allow(dead_code)]
pub fn enabled() -> bool {
    let daif: u64;
    // SAFETY: plain system register read.
    unsafe { asm!("mrs {}, daif", out(reg) daif, options(nomem, nostack, preserves_flags)) };
    daif & DAIF_I == 0
}

/// Mask interrupts; returns the previous state for [`restore`].
#[inline]
pub fn save_disable() -> IrqFlags {
    let daif: u64;
    // SAFETY: capture DAIF, then set PSTATE.I.
    unsafe {
        asm!("mrs {}, daif", "msr daifset, #2", out(reg) daif, options(nomem, nostack));
    }
    daif
}

/// # Safety
/// `flags` must come from `save_disable` on the same CPU, restored in reverse
/// order of saving.
#[inline]
pub unsafe fn restore(flags: IrqFlags) {
    asm!("msr daif, {}", in(reg) flags, options(nomem, nostack));
}

#[inline]
pub fn enable() {
    // SAFETY: deliberate interrupt enable.
    unsafe { asm!("msr daifclr, #2", options(nomem, nostack)) };
}

#[inline]
pub fn disable() {
    // SAFETY: deliberate interrupt disable.
    unsafe { asm!("msr daifset, #2", options(nomem, nostack)) };
}

/// Mask interrupts for the lifetime of the guard; nests naturally.
pub struct IrqGuard {
    flags: IrqFlags,
}

impl IrqGuard {
    #[inline]
    pub fn new() -> IrqGuard {
        IrqGuard { flags: save_disable() }
    }
}

impl Drop for IrqGuard {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: flags came from save_disable on the same stack.
        unsafe { restore(self.flags) };
    }
}

/// Sleep until the next interrupt (interrupts must be on to be taken).
#[inline]
pub fn halt() {
    // Let polling drivers (USB HID) run again before checking input. WFI
    // cannot be used until every input source has an interrupt path.
    crate::arch::cpu::relax();
}

/// Enable interrupts and sleep until one arrives, atomically (see header).
/// Returns with interrupts enabled.
#[inline]
pub fn wait() {
    halt();
}

/// Like [`wait`], from a context that runs masked: masked again on return.
#[inline]
pub fn idle_wait() {
    halt();
}

/// Mask interrupts and stop this CPU for good.
pub fn park() -> ! {
    for &b in b"machine parked -- safe to power off or reboot\r\n" {
        crate::arch::serial::write_byte(b);
    }
    halt_forever()
}

/// Same, without a word (the panic path prints its own report).
pub fn halt_forever() -> ! {
    loop {
        // SAFETY: deliberate final halt with interrupts masked.
        unsafe { asm!("msr daifset, #0xf", "wfi", options(nomem, nostack)) };
    }
}

/// MSI address/data for `vector`.  arm64 has no LAPIC message window: this
/// needs the GICv3 ITS (or GICv2m) -- not written yet.
pub fn msi_message(_vector: u8) -> (u32, u32) {
    todo!("arm64: MSI needs GICv3 ITS / GICv2m")
}

/// Fire the tick timer by absolute time `ns`.  Needs `arch::clock` (generic
/// timer, CNTFRQ_EL0 / CNTP_CVAL_EL0) -- not written yet.
pub fn arm_timer_at(_ns: u64) {
    let delta = _ns.saturating_sub(super::clock::now_ns()).max(1);
    let ticks = ((delta as u128 * super::clock::freq() as u128) / 1_000_000_000).max(1) as u64;
    let cval = super::clock::counter_value().wrapping_add(ticks);
    unsafe {
        asm!("msr cntv_cval_el0, {v}", "mov x9, #1", "msr cntv_ctl_el0, x9", "isb",
             v = in(reg) cval, out("x9") _, options(nomem, nostack));
    }
}

/// There are no legacy ISA IRQ lines on arm64 `virt`: nothing to unmask.
pub fn unmask_legacy(_irq: u8) {}

static GIC_VERSION: AtomicU8 = AtomicU8::new(0);

#[inline] fn gicc() -> usize { crate::arch::boot::gic_bases().2 }
#[inline] fn timer_irq() -> u32 { crate::arch::boot::timer_ppi() as u32 }

#[inline]
unsafe fn mmio_read(addr: usize) -> u32 { unsafe { core::ptr::read_volatile(addr as *const u32) } }
#[inline]
unsafe fn mmio_write(addr: usize, v: u32) { unsafe { core::ptr::write_volatile(addr as *mut u32, v) } }

global_asm!(r#"
    .section .text.vectors, "ax"
    .balign 2048
    .global arm64_vectors
arm64_vectors:
    .rept 16
    b arm64_exception_entry
    .space 124
    .endr
arm64_exception_entry:
    sub sp, sp, #288
    stp x0, x1, [sp, #0]
    stp x2, x3, [sp, #16]
    stp x4, x5, [sp, #32]
    stp x6, x7, [sp, #48]
    stp x8, x9, [sp, #64]
    stp x10, x11, [sp, #80]
    stp x12, x13, [sp, #96]
    stp x14, x15, [sp, #112]
    stp x16, x17, [sp, #128]
    stp x18, x19, [sp, #144]
    stp x20, x21, [sp, #160]
    stp x22, x23, [sp, #176]
    stp x24, x25, [sp, #192]
    stp x26, x27, [sp, #208]
    stp x28, x29, [sp, #224]
    str x30, [sp, #240]
    mrs x0, spsr_el1
    str x0, [sp, #264]
    and x1, x0, #0xf
    cbnz x1, 1f
    mrs x1, sp_el0
    b 2f
1:  add x1, sp, #288
2:  str x1, [sp, #248]
    mrs x0, elr_el1
    str x0, [sp, #256]
    mrs x0, esr_el1
    str x0, [sp, #272]
    mrs x0, far_el1
    str x0, [sp, #280]
    mov x0, sp
    bl arm64_exception_dispatch
    ldr x0, [sp, #256]
    msr elr_el1, x0
    ldr x0, [sp, #264]
    msr spsr_el1, x0
    and x1, x0, #0xf
    cbnz x1, 3f
    ldr x0, [sp, #248]
    msr sp_el0, x0
3:  ldp x0, x1, [sp, #0]
    ldp x2, x3, [sp, #16]
    ldp x4, x5, [sp, #32]
    ldp x6, x7, [sp, #48]
    ldp x8, x9, [sp, #64]
    ldp x10, x11, [sp, #80]
    ldp x12, x13, [sp, #96]
    ldp x14, x15, [sp, #112]
    ldp x16, x17, [sp, #128]
    ldp x18, x19, [sp, #144]
    ldp x20, x21, [sp, #160]
    ldp x22, x23, [sp, #176]
    ldp x24, x25, [sp, #192]
    ldp x26, x27, [sp, #208]
    ldp x28, x29, [sp, #224]
    ldr x30, [sp, #240]
    add sp, sp, #288
    eret
"#);

unsafe extern "C" { static arm64_vectors: u8; }

pub fn init() {
    let vbar = core::ptr::addr_of!(arm64_vectors) as u64;
    unsafe {
        asm!("msr vbar_el1, {v}", "isb", v = in(reg) vbar, options(nostack));
        // GICv3 advertises LPIs in GICD_TYPER[17] on QEMU virt. Avoid the
        // peripheral identification window: QEMU's GICv2 model faults there.
        let (dist, redist, cpuif, hint) = crate::arch::boot::gic_bases();
        let version = if hint != 0 { hint }
            else if mmio_read(dist + 0x004) & (1 << 17) != 0 { 3 } else { 2 };
        GIC_VERSION.store(version, Ordering::Release);
        if version == 3 {
            let w = mmio_read(redist + 0x14) & !(1 << 1);
            mmio_write(redist + 0x14, w);
            while mmio_read(redist + 0x14) & (1 << 2) != 0 { core::hint::spin_loop(); }
            let sre: u64;
            asm!("mrs {v}, icc_sre_el1", v = out(reg) sre, options(nomem, nostack));
            asm!("msr icc_sre_el1, {v}", "isb", v = in(reg) (sre | 1), options(nomem, nostack));
            asm!("msr icc_pmr_el1, {v}", "msr icc_igrpen1_el1, {v}", "isb",
                 v = in(reg) 0xffu64, options(nomem, nostack));
            mmio_write(dist, (1 << 4) | (1 << 1));
            mmio_write(redist + 0x10080, 1 << timer_irq());
            mmio_write(redist + 0x10100, 1 << timer_irq());
        } else {
            // Legacy memory-mapped CPU interface used by QEMU's default `virt`.
            mmio_write(dist + 0x000, 1 << 1); // Group 1 enable
            mmio_write(dist + 0x080, 1 << timer_irq()); // PPI in Group 1
            mmio_write(dist + 0x100, 1 << timer_irq());
            mmio_write(cpuif + 0x004, 0xFF); // priority mask
            mmio_write(cpuif + 0x000, 1 << 1); // Group 1 enable
        }
    }
}

pub fn gic_version() -> u8 { GIC_VERSION.load(Ordering::Acquire) }

#[no_mangle]
extern "C" fn arm64_exception_dispatch(frame: &mut super::frame::Arm64Frame) {
    if frame.trap_number() == 0 {
        let iar: u64 = unsafe {
            if gic_version() >= 3 {
                let v: u64;
                asm!("mrs {v}, icc_iar1_el1", v = out(reg) v, options(nomem, nostack));
                v
            } else {
                mmio_read(gicc() + 0x00C) as u64
            }
        };
        let id = (iar & 0x00ff_ffff) as u32;
        if id == timer_irq() {
            crate::hw::tick::on_tick(frame.from_user());
            arm_timer_at(super::clock::now_ns().saturating_add(10_000_000));
        }
        unsafe {
            if gic_version() >= 3 {
                asm!("msr icc_eoir1_el1, {v}", v = in(reg) iar, options(nomem, nostack));
            } else {
                mmio_write(gicc() + 0x010, iar as u32);
            }
        }
    } else {
        crate::kprintln!("ARM64 exception: esr={:#x} pc={:#x} far={:#x}", frame.esr, frame.pc, frame.far);
        halt_forever();
    }
}
