// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Interrupt masking: the portable kernel's only way to touch the CPU's
// interrupt-enable state.  Every port provides this module with the same
// names (see arch/README.md); the portable code never spells `cli`, `sti`
// or RFLAGS.
//
//   IrqFlags       opaque saved interrupt state (fits a u64)
//   enabled()      are interrupts on right now?
//   save_disable() mask interrupts, return what to give back to `restore`
//   restore(f)     put the state saved by `save_disable` back
//   enable() / disable()
//   IrqGuard       RAII form of save_disable / restore (nests naturally)
//   halt()         sleep until the next interrupt (interrupts must be on)
//   wait()         enable interrupts and sleep until one arrives, atomically
//   idle_wait()    like `wait`, from a context that runs masked: masked again
//                  on return
//   park() -> !    mask interrupts and stop this CPU for good
//
// x86-64: the state is RFLAGS, `cli`/`sti`, `hlt`.

use core::arch::asm;

/// Saved interrupt state, as returned by [`save_disable`].
pub type IrqFlags = u64;

/// RFLAGS.IF
const RFLAGS_IF: u64 = 0x200;

/// Are interrupts enabled right now?
#[inline]
#[allow(dead_code)]
pub fn enabled() -> bool {
    let flags: u64;
    // SAFETY: plain flag register read.
    unsafe { asm!("pushfq\npop {}", out(reg) flags) };
    flags & RFLAGS_IF != 0
}

/// Disable interrupts; returns the previous state so it can be restored.
/// NOTE: no `preserves_flags` here -- `cli` modifies RFLAGS by design.
#[inline]
pub fn save_disable() -> IrqFlags {
    let flags: u64;
    // SAFETY: standard cli with the old RFLAGS captured first.
    unsafe { asm!("pushfq\npop {}\ncli", out(reg) flags) };
    flags
}

/// Restore the interrupt state saved by [`save_disable`].
///
/// # Safety
/// `flags` must come from `save_disable` on the same CPU, on the same stack
/// discipline (restore in reverse order of saving).
#[inline]
pub unsafe fn restore(flags: IrqFlags) {
    asm!("push {}\npopfq", in(reg) flags);
}

/// Enable interrupts.  (No `preserves_flags`: `sti` modifies RFLAGS.)
#[inline]
pub fn enable() {
    // SAFETY: deliberate interrupt enable.
    unsafe { asm!("sti", options(nomem, nostack)) };
}

/// Disable interrupts.  (No `preserves_flags`: `cli` modifies RFLAGS.)
#[inline]
pub fn disable() {
    // SAFETY: deliberate interrupt disable.
    unsafe { asm!("cli", options(nomem, nostack)) };
}

/// Disable interrupts for the lifetime of the guard.  Each guard restores the
/// state it captured, so nesting works naturally: an inner guard taken while
/// interrupts are already masked saves "masked" and keeps them masked on drop.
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

/// Halt until the next interrupt.  Interrupts must be enabled for this to
/// ever return; the tick keeps a 100 Hz heartbeat so even a quiet machine
/// wakes up regularly.
#[inline]
pub fn halt() {
    // SAFETY: hlt is idempotent and safe in any privilege-0 context.
    unsafe { asm!("hlt", options(nomem, nostack, preserves_flags)) };
}

/// Enable interrupts and sleep until one arrives.  No trailing disable: the
/// handler's return restores the "enabled" state, so the caller comes back
/// with interrupts in the state it found them (the AHCI / HAL wait loops).
/// `sti; hlt`: the CPU delays delivery by one instruction after `sti`, so the
/// wake-up cannot slip between the two.
#[inline]
pub fn wait() {
    // SAFETY: deliberate enable + halt.
    unsafe { asm!("sti", "hlt", options(nomem, nostack)) };
}

/// Sleep until the next interrupt, from a context that runs with interrupts
/// masked: `sti; hlt` (see [`wait`]), then mask again.  Used by the
/// scheduler's idle loop while only sleeping processes remain.
#[inline]
pub fn idle_wait() {
    // SAFETY: deliberate enable/halt/disable sequence, masked again after.
    unsafe { asm!("sti", "hlt", "cli", options(nomem, nostack)) };
}

/// Interrupts off, halt forever.  Used after fatal exceptions.
pub fn park() -> ! {
    crate::kprintln!("machine parked (cli; hlt) -- safe to power off or reboot");
    halt_forever()
}

/// Interrupts off, halt forever, without a word (the panic path prints its
/// own report first).
pub fn halt_forever() -> ! {
    loop {
        // SAFETY: deliberate final halt with interrupts masked.
        unsafe { asm!("cli", "hlt", options(nomem, nostack)) };
    }
}

/// The address/data pair an MSI capability has to be programmed with so the
/// device's interrupt arrives on the boot CPU as `vector` (edge, fixed
/// delivery).  Returns `(address, data)`.
///
/// x86: the LAPIC message address 0xFEE0_0000 | (APIC id << 12), the vector
/// in the data word.
pub fn msi_message(vector: u8) -> (u32, u32) {
    (0xFEE0_0000 | ((super::apic::lapic_id() as u32) << 12), vector as u32)
}

/// Make sure the tick timer fires by absolute time `ns` (the nanosecond
/// clock's scale), so a sleeper wakes on time.  A no-op when the timer runs
/// periodically.  x86: the LAPIC one-shot deadline.
pub fn arm_timer_at(ns: u64) {
    super::apic::arm_at(ns);
}

/// Unmask a legacy (ISA) IRQ line on whichever controller is in charge:
/// the I/O APIC once the APIC is up, the 8259 before that.
pub fn unmask_legacy(irq: u8) {
    if super::apic::enabled() {
        super::apic::unmask(irq);
    } else {
        super::pic::unmask(irq);
    }
}
