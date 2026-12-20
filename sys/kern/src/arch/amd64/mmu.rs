// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Address-translation primitives of the x86-64 MMU: the root of the page
// tables, TLB invalidation, the faulting address, and the memory-type
// (PAT) setup for write-combining.  Every port provides this module with
// the same names (see arch/README.md); the page-table *format* is still
// the x86-64 4-level one, spelled in mem/vmm.rs.
//
//   root() / set_root(pa)    the page-table root register (CR3 / TTBR)
//   flush_page(va)           invalidate one page of the current space
//   fault_addr()             the address of the last page fault (CR2 / FAR)
//   enable_write_combining() make "PWT-only" mappings write-combining
//   has_1g_pages()           can the kernel map 1 GiB pages?
//   enable_nx()              allow the no-execute bit in table entries

pub use super::regs::{invlpg as flush_page, read_cr2 as fault_addr, read_cr3 as root, write_cr3 as set_root};

const IA32_PAT: u32 = 0x277;

/// Allow the no-execute bit in page-table entries (EFER.NXE).  Must run
/// before any entry with the bit set exists: with NXE off, bit 63 faults as
/// a reserved bit.  Boot context only.
pub fn enable_nx() {
    // SAFETY: MSR access in boot context.
    unsafe {
        let efer = super::io::rdmsr(0xC000_0080);
        super::io::wrmsr(0xC000_0080, efer | (1 << 11));
    }
}

/// 1 GiB pages (CPUID.80000001H:EDX[26]).
pub fn has_1g_pages() -> bool {
    super::cpu::Cpu::detect().has(super::cpu::Feature::Pdpe1Gb)
}

/// Make PAT entry 1 -- the one a PWT-only mapping selects -- write-combining
/// (type 0x01), leaving the other seven as the firmware set them.  The
/// reset value has entry 1 = write-through, which the kernel never uses, so
/// nothing else changes meaning.  Returns false (and touches nothing) when
/// the CPU has no PAT.
///
/// Only the boot CPU runs when this is called; any application processor
/// brought up later has to write the same value, or its view of the
/// framebuffer would differ from the boot CPU's.
pub fn enable_write_combining() -> bool {
    // CPUID.1:EDX bit 16 = PAT, bit 5 = MSR.
    let edx = super::cpu::cpuid(1, 0).edx;
    if edx & (1 << 16) == 0 || edx & (1 << 5) == 0 {
        return false;
    }
    // SAFETY: IA32_PAT exists when CPUID reports PAT; the new value only
    // changes entry 1 to a valid type (WC = 1).
    unsafe {
        let cur = super::io::rdmsr(IA32_PAT);
        let new = (cur & !(0xFFu64 << 8)) | (0x01u64 << 8);
        if new != cur {
            super::io::wrmsr(IA32_PAT, new);
        }
    }
    true
}
