// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Address-translation primitives, arm64 (same names as arch/amd64/mmu.rs).
//
// Split-table model: the user half lives under TTBR0_EL1 and is what
// `root` / `set_root` switch; the kernel half (TTBR1_EL1) is installed once
// at boot and never changes -- the arm64 counterpart of x86's shared upper
// PML4 half.  No ASIDs yet (all processes run as ASID 0), so a root switch
// flushes the TLB, like a CR3 write does.
//
// NOT DONE: the page-table *format* is still the x86-64 one in mem/vmm.rs
// (README, "Known couplings"); these are only the register-level primitives.
//
// The functions are safe `fn`s (the amd64 ones are re-exports of unsafe
// register helpers that callers wrap in `unsafe`); keep them so, call sites
// then compile either way.

use core::arch::asm;

/// Snapshot the active translation controls. QEMU's direct ELF boot enters
/// with the MMU disabled, so TTBR/TCR values may be stale and are only
/// reported when SCTLR_EL1.M says translation is enabled.
pub fn translation_state() -> (bool, u64, u64, u64, u64) {
    let (sctlr, tcr, ttbr0, ttbr1, mair): (u64, u64, u64, u64, u64);
    // SAFETY: read-only system registers at the kernel's current exception level.
    unsafe {
        asm!("mrs {0}, sctlr_el1", "mrs {1}, tcr_el1", "mrs {2}, ttbr0_el1",
             "mrs {3}, ttbr1_el1", "mrs {4}, mair_el1",
             out(reg) sctlr, out(reg) tcr, out(reg) ttbr0, out(reg) ttbr1,
             out(reg) mair, options(nomem, nostack, preserves_flags));
    }
    (sctlr & 1 != 0, tcr, ttbr0 & TTBR_BADDR_MASK, ttbr1 & TTBR_BADDR_MASK, mair)
}

/// TTBR0_EL1.BADDR: bits 47:12 for a 4 KiB-aligned table (ASID bits dropped).
const TTBR_BADDR_MASK: u64 = 0x0000_FFFF_FFFF_F000;

/// The user page-table root (physical address).
pub fn root() -> u64 {
    let v: u64;
    // SAFETY: read-only system register.
    unsafe { asm!("mrs {}, ttbr0_el1", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v & TTBR_BADDR_MASK
}

/// Install a new user page-table root and flush the TLB.  `pa` must be the
/// physical address of a valid top-level table.
pub fn set_root(pa: u64) {
    // SAFETY: the caller hands a valid root (same contract as a CR3 write).
    unsafe {
        asm!("msr ttbr0_el1, {}", "isb", "tlbi vmalle1is", "dsb ish", "isb",
             in(reg) pa & TTBR_BADDR_MASK, options(nostack));
    }
}

/// Invalidate the TLB entries of the page containing `va` (all ASIDs).
pub fn flush_page(va: u64) {
    // SAFETY: TLB maintenance has no memory-safety side effect.
    unsafe {
        asm!("dsb ishst", "tlbi vaae1is, {}", "dsb ish", "isb", in(reg) va >> 12, options(nostack));
    }
}

/// The address of the last data / instruction abort (FAR_EL1).
pub fn fault_addr() -> u64 {
    let v: u64;
    // SAFETY: read-only system register.
    unsafe { asm!("mrs {}, far_el1", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v
}

/// Nothing to enable: AArch64 table entries always carry XN / PXN / UXN.
pub fn enable_nx() {}

/// Write-combining is a MAIR attribute on arm64 (Normal Non-cacheable), not
/// a PAT tweak; not wired up yet, so report that it is unavailable.
pub fn enable_write_combining() -> bool {
    false
}

/// Level-1 block descriptors map 1 GiB with the 4 KiB granule.
pub fn has_1g_pages() -> bool {
    true
}
