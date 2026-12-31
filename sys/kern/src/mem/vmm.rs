// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Virtual memory manager: builds the kernel's own page tables, switches to
// them, and provides map/translate helpers plus the direct map.
//
// Final layout (long mode, 4 KiB / 2 MiB / 1 GiB pages, NX enabled):
//
//   0x0000_0000_0000_0000 .. 0x0000_0100_0000_0000  identity, first 4 GiB
//         (boot info, memory map, VGA text, MMIO, legacy)
//   0x5000_0000_0000_0000                           crash-test page (on demand)
//   0x0000_0080_0000_0000 .. 0x0000_4000_0000_0000  user space (PML4 slots
//         1..127, per process -- phase 2):
//         USER_CODE_BASE  first user page (program image)
//         USER_STACK_TOP  initial user RSP, the stack grows down from here
//   0xFFFF_8880_0000_0000 .. +RAM                    direct map (phys -> virt)
//   0xFFFF_FFFF_8002_0000 ..                         kernel image, W^X:
//         .text r-x   .rodata r--(NX)   .data/.bss rw-(NX)
//   0xFFFF_FFFF_9000_0000 .. +16 MiB                 kernel heap (rw-, NX)
//   0xFFFF_FFFF_A000_0000 .. +<=48 MiB               framebuffer back buffer (rw-, NX)
//   0xFFFF_FFFF_B000_0000 .. +64 MiB                 kernel modules, W^X (kmod/mod.rs)
//
// While the tables are being built we still run on the loader's tables, so
// table pages are reached through the identity map; after the switch the
// map_4k/map_2m helpers use the direct map.
//
// `AddressSpace` (bottom of the file) is the per-process half: one PML4 per
// user program, kernel slots shared, user slots owned and freed on drop.

use core::sync::atomic::{AtomicBool, Ordering};

use crate::boot::{BootInfo, FLAG_FB};
use crate::arch::TrapFrame;

pub const PAGE: u64 = 4096;
pub const PAGE_2M: u64 = 2 * 1024 * 1024;
/// What one page table covers.
const PT_SPAN: u64 = PAGE * 512;
pub const PAGE_1G: u64 = 1024 * 1024 * 1024;
pub const KERNBASE: u64 = 0xFFFF_FFFF_8000_0000;
#[cfg(target_arch = "x86_64")]
pub const DIRECT_MAP_BASE: u64 = 0xFFFF_8880_0000_0000;
#[cfg(target_arch = "aarch64")]
pub const DIRECT_MAP_BASE: u64 = 0; // identity map while ARM64 MMU is off
#[cfg(target_arch = "x86_64")]
pub const HEAP_BASE: u64 = KERNBASE + 0x1000_0000; // +256 MiB above KERNBASE
#[cfg(target_arch = "aarch64")]
pub const HEAP_BASE: u64 = 0x4100_0000; // reserved identity-mapped bootstrap heap
pub const HEAP_SIZE: u64 = 16 * 1024 * 1024;

/// Address the `crash page` command faults on; recovered by the #PF handler.
/// Canonical, unmapped, far from anything we build.
pub const CRASH_TEST_ADDR: u64 = 0x0000_5000_0000_0000;

/// First virtual address of user space (PML4 slot 1).
pub const USER_BASE: u64 = 1 << 39;
/// End (exclusive) of user space: PML4 slots 1..127.
pub const USER_END: u64 = 128 << 39;
/// The flat program image is copied here (mapped r-x).
pub const USER_CODE_BASE: u64 = USER_BASE;
/// Initial user RSP; the stack grows down, the page under it is a guard.
pub const USER_STACK_TOP: u64 = USER_END;
/// The signal-return trampoline page (phase 2.5): 16 bytes of r-x code at a
/// fixed address, the last page below the mmap region: above any loaded image
/// (`elf::MAX_IMAGE_SPAN`) and the `brk` heap, which stops there.  Mapped into every user address space.  A signal handler
/// "returns" onto this code, which makes the `sigreturn` syscall; the kernel
/// then restores the register state it pushed on the user stack at delivery.
pub const USER_SIGCODE: u64 = USER_MMAP_BASE - PAGE;
/// Where `mmap` hands out anonymous / private file mappings (phase 3.1):
/// far above any loaded image and far below the stack, with the `brk` heap
/// growing below it.  First-fit, page-granular, upward.
pub const USER_MMAP_BASE: u64 = USER_BASE + (4 << 30);
/// Where the ELF loader (phase 3.2, last step) maps the program interpreter
/// (`PT_INTERP` -- mlibc's `ld.so`) when the executable is dynamically
/// linked: 2 GiB above the mmap region so the first-fit allocator simply
/// routes around the image, while the `brk` heap, capped below
/// USER_MMAP_BASE, can never grow into it.  The interpreter is an `ET_DYN`
/// mapped at this base and left unrelocated: it relocates itself (its
/// `_start` runs `relocateSelf`) and then relocates the main program from
/// the `AT_PHDR` / `AT_PHNUM` / `AT_ENTRY` / `AT_BASE` auxv entries.
pub const USER_INTERP_BASE: u64 = USER_MMAP_BASE + (2 << 30);

// PTE bits
const P: u64 = 1;
const RW: u64 = 2;
const US: u64 = 4;
const PS: u64 = 0x80;
/// Page-level write-through bit.  With PAT entry 1 reprogrammed to
/// write-combining (`enable_pat_wc`), a mapping with PWT alone (PCD = 0,
/// PAT = 0) is a write-combining one -- what the framebuffer wants.
const PWT: u64 = 0x08;
const NX: u64 = 1 << 63;
/// Software-available PTE bit 9: the page is shared copy-on-write.  On such
/// a page the RW bit is cleared (even for writable data), so the first write
/// raises #PF; the handler (below) resolves it by copying (or re-arming RW
/// when the page has become exclusively owned again).
const COW: u64 = 1 << 9;
/// Software-available PTE bit 10: a shared device / GEM page (a DRM buffer
/// mapped MAP_SHARED).  `fork` shares such a page as is -- both sides keep
/// RW, no COW -- because parent and child must keep seeing the same pixels
/// (Xorg forks xkbcomp *after* mapping its framebuffer).
const SHARED: u64 = 1 << 10;

/// The PTE bit vocabulary other memory modules read and write (the swap
/// marker and slot encoding live in mem/swap.rs, the demand service in
/// mem/demand.rs, the sweeper in mem/reclaim.rs).
pub mod pte_flags {
    pub const P: u64 = super::P;
    pub const RW: u64 = super::RW;
    pub const US: u64 = super::US;
    pub const NX: u64 = super::NX;
    /// Page-level accessed bit (hardware-set, the sweeper's clock hand).
    pub const A: u64 = 1 << 5;
    pub const COW: u64 = super::COW;
    pub const SHARED: u64 = super::SHARED;
    pub const PHYS_MASK: u64 = super::PHYS_MASK;
}

/// PML4 slots (0..256) the kernel owns in every address space.  Filled once
/// at the end of `init` so user spaces share them and never reuse them.
static mut KERNEL_SLOTS: [u64; 4] = [0; 4];

const PHYS_MASK: u64 = 0x000F_FFFF_FFFF_F000;
const PHYS_MASK_2M: u64 = 0x000F_FFFF_FFE0_0000;
const PHYS_MASK_1G: u64 = 0x0000_FFFF_C000_0000;

/// Physical address of our PML4 (0 until the switch).
static mut PML4: u64 = 0;
static READY: AtomicBool = AtomicBool::new(false);
static mut PAGES_MAPPED: u64 = 0;

// Linker symbols describing the kernel image layout (linker.ld).
unsafe extern "C" {
    static __text_start: u8;
    static __text_end: u8;
    static __rodata_start: u8;
    static __rodata_end: u8;
    static __kallsyms_end: u8;
    static __data_start: u8;
    static __bss_end: u8;
    static __kernel_end: u8;
}

// ------------------------------------------------------ table access helpers
// Two access modes: identity (before the CR3 switch -- the loader maps the
// first 4 GiB 1:1) and direct map (after the switch, works everywhere).

#[inline]
unsafe fn tw_boot(table: u64, idx: usize, val: u64) {
    ((table + (idx as u64) * 8) as *mut u64).write_volatile(val);
}

#[inline]
unsafe fn tr_boot(table: u64, idx: usize) -> u64 {
    ((table + (idx as u64) * 8) as *const u64).read_volatile()
}

#[inline]
unsafe fn tw_live(table: u64, idx: usize, val: u64) {
    ((DIRECT_MAP_BASE + table + (idx as u64) * 8) as *mut u64).write_volatile(val);
}

#[inline]
unsafe fn tr_live(table: u64, idx: usize) -> u64 {
    ((DIRECT_MAP_BASE + table + (idx as u64) * 8) as *const u64).read_volatile()
}

/// Walk one level using the live (direct map) tables.  Allocates the next
/// table when missing.  Returns the next table's physical address, or None
/// when a huge page blocks the walk or allocation failed.
unsafe fn walk_live(table: u64, idx: usize) -> Option<u64> {
    let e = tr_live(table, idx);
    if e & P == 0 {
        let t = crate::mem::pmm::alloc_page()?;
        tw_live(table, idx, t | P | RW);
        Some(t)
    } else {
        if e & PS != 0 {
            return None;
        }
        Some(e & PHYS_MASK)
    }
}

/// Map one physical page at `virt` with `flags` in the live tables.
pub fn map_4k(virt: u64, phys: u64, flags: u64) -> bool {
    if virt & (PAGE - 1) != 0 || phys & (PAGE - 1) != 0 {
        return false;
    }
    // SAFETY: table accesses go through the direct map; single CPU with
    // interrupts masked at every call site.
    unsafe {
        let pml4 = PML4;
        if pml4 == 0 {
            return false;
        }
        let i4 = ((virt >> 39) & 0x1FF) as usize;
        let i3 = ((virt >> 30) & 0x1FF) as usize;
        let i2 = ((virt >> 21) & 0x1FF) as usize;
        let i1 = ((virt >> 12) & 0x1FF) as usize;

        let Some(pdpt) = walk_live(pml4, i4) else { return false };
        let Some(pd) = walk_live(pdpt, i3) else { return false };
        let Some(pt) = walk_live(pd, i2) else { return false };
        if tr_live(pt, i1) & P != 0 {
            return false; // already mapped
        }
        tw_live(pt, i1, phys | P | flags);
        PAGES_MAPPED += 1;
        true
    }
}

/// Undo `map_4k`: the physical page that was there, for the caller to free.
/// Only this CPU's TLB is flushed: the others never run what is mapped so.
#[cfg(target_arch = "x86_64")]
pub fn unmap_4k(virt: u64) -> Option<u64> {
    // SAFETY: as map_4k; every level is checked before it is followed.
    unsafe {
        let mut table = PML4;
        for shift in [39, 30, 21] {
            let e = tr_live(table, ((virt >> shift) & 0x1FF) as usize);
            if table == 0 || e & P == 0 || e & PS != 0 {
                return None;
            }
            table = e & PHYS_MASK;
        }
        let i1 = ((virt >> 12) & 0x1FF) as usize;
        let e = tr_live(table, i1);
        if e & P == 0 {
            return None;
        }
        tw_live(table, i1, 0);
        crate::arch::regs::invlpg(virt);
        PAGES_MAPPED -= 1;
        Some(e & PHYS_MASK)
    }
}

/// Map a 2 MiB huge page at `virt` in the live tables.
#[allow(dead_code)] // 2 MiB mapping arrives with the slab allocator
pub fn map_2m(virt: u64, phys: u64, flags: u64) -> bool {
    if virt & (PAGE_2M - 1) != 0 || phys & (PAGE_2M - 1) != 0 {
        return false;
    }
    // SAFETY: as map_4k.
    unsafe {
        let pml4 = PML4;
        if pml4 == 0 {
            return false;
        }
        let i4 = ((virt >> 39) & 0x1FF) as usize;
        let i3 = ((virt >> 30) & 0x1FF) as usize;
        let i2 = ((virt >> 21) & 0x1FF) as usize;

        let Some(pdpt) = walk_live(pml4, i4) else { return false };
        let Some(pd) = walk_live(pdpt, i3) else { return false };
        if tr_live(pd, i2) & P != 0 {
            return false;
        }
        tw_live(pd, i2, phys | P | RW | PS | flags);
        PAGES_MAPPED += 512;
        true
    }
}

/// Physical address currently mapped at `virt`, if any.
pub fn translate(virt: u64) -> Option<u64> {
    // SAFETY: read-only walk of the live tables.
    unsafe {
        let pml4 = PML4;
        if pml4 == 0 {
            return None;
        }
        let i4 = ((virt >> 39) & 0x1FF) as usize;
        let i3 = ((virt >> 30) & 0x1FF) as usize;
        let i2 = ((virt >> 21) & 0x1FF) as usize;
        let i1 = ((virt >> 12) & 0x1FF) as usize;

        let e = tr_live(pml4, i4);
        if e & P == 0 {
            return None;
        }
        let e = tr_live(e & PHYS_MASK, i3);
        if e & P == 0 {
            return None;
        }
        if e & PS != 0 {
            return Some((e & PHYS_MASK_1G) | (virt & (PAGE_1G - 1)));
        }
        let e = tr_live(e & PHYS_MASK, i2);
        if e & P == 0 {
            return None;
        }
        if e & PS != 0 {
            return Some((e & PHYS_MASK_2M) | (virt & (PAGE_2M - 1)));
        }
        let e = tr_live(e & PHYS_MASK, i1);
        if e & P == 0 {
            return None;
        }
        Some((e & PHYS_MASK) | (virt & (PAGE - 1)))
    }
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
fn enable_pat_wc() -> bool {
    crate::arch::mmu::enable_write_combining()
}

/// Build the kernel page tables and switch CR3.
pub fn init(bi: &BootInfo) -> bool {
    #[cfg(target_arch = "aarch64")]
    {
        // The current arm64 bring-up runs with the loader's MMU-off identity
        // address space. The linker reserves the heap below the first 32 MiB
        // of QEMU RAM; user mappings need the arm64 page-table backend.
        let _ = bi;
        return true;
    }
    // NX first: a PTE with bit 63 set faults as "reserved bit" when NXE
    // is off, so the bit must be live before any NX entry exists.
    crate::arch::mmu::enable_nx();

    let Some(pml4) = crate::mem::pmm::alloc_page() else { return false };

    // ---- kernel image, W^X, from the linker symbols ---------------------
    let kv = bi.kernel_virt;
    let kp = bi.kernel_phys;
    // Linker symbols live in our own image; reading their addresses is safe.
    let (text_s, text_e) = (
        core::ptr::addr_of!(__text_start) as u64,
        core::ptr::addr_of!(__text_end) as u64,
    );
    // Read-only range: .rodata AND the fixed-size .kallsyms that follows it
    // (the padding between them is mapped too, as one contiguous range).
    let (ro_s, ro_e) = (
        core::ptr::addr_of!(__rodata_start) as u64,
        core::ptr::addr_of!(__kallsyms_end) as u64,
    );
    // Writable range: .data, .got and .bss, up to the page-aligned end of the
    // image (__kernel_end).  Mapping only to __bss_end was wrong: the linker
    // placed .got right after it, and its last bytes could land on a page
    // that was never mapped.
    let (data_s, data_e) = (
        core::ptr::addr_of!(__data_start) as u64,
        core::ptr::addr_of!(__kernel_end) as u64,
    );
    debug_assert!(ro_e >= core::ptr::addr_of!(__rodata_end) as u64);
    debug_assert!(data_e >= core::ptr::addr_of!(__bss_end) as u64);

    let mut ok = true;
    // SAFETY: boot-time table building through the identity map.
    unsafe fn map_boot(root: u64, from: u64, to: u64, kv: u64, kp: u64, flags: u64) -> bool {
        let mut all_ok = true;
        let mut v = from & !(PAGE - 1);
        while v < to {
            let phys = v - kv + kp;
            let i4 = ((v >> 39) & 0x1FF) as usize;
            let i3 = ((v >> 30) & 0x1FF) as usize;
            let i2 = ((v >> 21) & 0x1FF) as usize;
            let i1 = ((v >> 12) & 0x1FF) as usize;

            let e = tr_boot(root, i4);
            let pdpt = if e & P == 0 {
                match crate::mem::pmm::alloc_page() {
                    Some(t) => {
                        tw_boot(root, i4, t | P | RW);
                        t
                    }
                    None => {
                        all_ok = false;
                        break;
                    }
                }
            } else {
                e & PHYS_MASK
            };
            let e = tr_boot(pdpt, i3);
            let pd = if e & P == 0 {
                match crate::mem::pmm::alloc_page() {
                    Some(t) => {
                        tw_boot(pdpt, i3, t | P | RW);
                        t
                    }
                    None => {
                        all_ok = false;
                        break;
                    }
                }
            } else {
                e & PHYS_MASK
            };
            let e = tr_boot(pd, i2);
            let pt = if e & P == 0 {
                match crate::mem::pmm::alloc_page() {
                    Some(t) => {
                        tw_boot(pd, i2, t | P | RW);
                        t
                    }
                    None => {
                        all_ok = false;
                        break;
                    }
                }
            } else {
                e & PHYS_MASK
            };
            if tr_boot(pt, i1) & P == 0 {
                tw_boot(pt, i1, phys | P | flags);
                PAGES_MAPPED += 1;
            }
            v += PAGE;
        }
        all_ok
    }

    // .text: present, executable, read-only.
    // SAFETY: boot-time table building through the identity map.
    unsafe {
        ok &= map_boot(pml4, text_s, text_e, kv, kp, 0);
        // .rodata: present, no execute.
        ok &= map_boot(pml4, ro_s, ro_e, kv, kp, NX);
        // .data + .bss: present, writable, no execute.
        ok &= map_boot(pml4, data_s, data_e, kv, kp, RW | NX);
    }

    // ---- write-combining for the framebuffer -----------------------------
    // The 2 MiB leaves that cover the screen get PWT; with PAT entry 1 set
    // to write-combining the CPU then merges the console's stores into
    // bursts instead of one PCIe transaction per store.  On a passthrough
    // GPU (VRAM behind PCIe, uncached by default) that is the difference
    // between a scroll that takes a second and one that does not show.
    // Without PAT support the leaves stay as they were.
    let (fb_lo, fb_hi, fb_attr) = if bi.flags & FLAG_FB != 0 && bi.fb.addr != 0 {
        let end = bi.fb.addr + (bi.fb.pitch as u64) * (bi.fb.height as u64);
        let attr = if enable_pat_wc() { PWT } else { 0 };
        (bi.fb.addr & !(PAGE_2M - 1), end, attr)
    } else {
        (0, 0, 0)
    };

    // ---- identity map: first 4 GiB ---------------------------------------
    // PML4[0] -> one PDPT -> one PD per GiB -> 512 x 2 MiB leaves.
    // (A PDPT entry with PS set would be a 1 GiB page: never put 2 MiB
    // addresses there, the reserved bits fault.)
    // SAFETY: entries written into freshly allocated tables.
    unsafe {
        let Some(pdpt) = crate::mem::pmm::alloc_page() else { return false };
        tw_boot(pml4, 0, pdpt | P | RW);
        for gib in 0..4u64 {
            let Some(pd) = crate::mem::pmm::alloc_page() else { return false };
            tw_boot(pdpt, gib as usize, pd | P | RW);
            for i in 0..512usize {
                let phys = (gib << 30) + ((i as u64) << 21);
                let wc = if phys >= fb_lo && phys < fb_hi { fb_attr } else { 0 };
                tw_boot(pd, i, phys | P | RW | PS | wc);
            }
        }
    }

    // ---- direct map over managed RAM (NX, RW) ----------------------------
    let top = crate::mem::pmm::stats_snapshot().top.max(1 << 32);
    let pdpe1g = crate::arch::mmu::has_1g_pages();
    // SAFETY: as above.
    unsafe {
        let mut covered: u64 = 0;
        while covered < top {
            let va = DIRECT_MAP_BASE + covered;
            let i4 = ((va >> 39) & 0x1FF) as usize;
            let i3 = ((va >> 30) & 0x1FF) as usize;
            let i2 = ((va >> 21) & 0x1FF) as usize;

            let e = tr_boot(pml4, i4);
            let pdpt = if e & P == 0 {
                match crate::mem::pmm::alloc_page() {
                    Some(t) => {
                        tw_boot(pml4, i4, t | P | RW);
                        t
                    }
                    None => return false,
                }
            } else {
                e & PHYS_MASK
            };

            if pdpe1g && top - covered >= PAGE_1G {
                if tr_boot(pdpt, i3) & P == 0 {
                    tw_boot(pdpt, i3, covered | P | RW | PS | NX);
                    covered += PAGE_1G;
                    continue;
                }
            }

            let e = tr_boot(pdpt, i3);
            let pd = if e & P == 0 {
                match crate::mem::pmm::alloc_page() {
                    Some(t) => {
                        tw_boot(pdpt, i3, t | P | RW);
                        t
                    }
                    None => return false,
                }
            } else {
                e & PHYS_MASK
            };
            if tr_boot(pd, i2) & P == 0 {
                tw_boot(pd, i2, covered | P | RW | PS | NX);
            }
            covered += PAGE_2M;
        }
    }

    // ---- identity mapping for a framebuffer above 4 GiB -------------------
    if bi.flags & FLAG_FB != 0 && bi.fb.addr >= (1 << 32) && bi.fb.addr != 0 {
        let fb_end = bi.fb.addr + (bi.fb.pitch as u64) * (bi.fb.height as u64);
        let mut v = bi.fb.addr & !(PAGE_2M - 1);
        // SAFETY: as above.
        unsafe {
            while v < fb_end {
                let i4 = ((v >> 39) & 0x1FF) as usize;
                let i3 = ((v >> 30) & 0x1FF) as usize;
                let i2 = ((v >> 21) & 0x1FF) as usize;
                let e = tr_boot(pml4, i4);
                let pdpt = if e & P == 0 {
                    match crate::mem::pmm::alloc_page() {
                        Some(t) => {
                            tw_boot(pml4, i4, t | P | RW);
                            t
                        }
                        None => break,
                    }
                } else {
                    e & PHYS_MASK
                };
                let e = tr_boot(pdpt, i3);
                let pd = if e & P == 0 {
                    match crate::mem::pmm::alloc_page() {
                        Some(t) => {
                            tw_boot(pdpt, i3, t | P | RW);
                            t
                        }
                        None => break,
                    }
                } else {
                    e & PHYS_MASK
                };
                if tr_boot(pd, i2) & P == 0 {
                    tw_boot(pd, i2, (v & PHYS_MASK_2M) | P | RW | PS | fb_attr);
                }
                v += PAGE_2M;
            }
        }
    }

    // ---- switch ------------------------------------------------------------
    // SAFETY: the new tables map the running kernel identically (same leaf
    // entries for the image), so the next instruction fetch resolves fine.
    unsafe {
        PML4 = pml4;
        crate::arch::mmu::set_root(pml4);
    }
    // From here on page-table edits go through the direct map; high memory
    // can be handed out by the PMM too.
    crate::mem::pmm::allow_high();
    READY.store(true, Ordering::Release);

    // Remember which lower-half slots the kernel owns (identity map, maybe a
    // framebuffer above 4 GiB) so user address spaces share and never reuse
    // them.
    // SAFETY: read-only walk of the live PML4 through the direct map, at
    // boot with interrupts off.
    unsafe {
        for i in 0..256usize {
            if tr_live(pml4, i) & P != 0 {
                KERNEL_SLOTS[i / 64] |= 1u64 << (i % 64);
            }
        }
    }
    ok
}

/// Map up to `size` bytes of the heap region with 4 KiB pages (called by
/// heap::init).  Stops at the first page the PMM cannot supply and returns
/// the number of bytes actually mapped, contiguous from HEAP_BASE.
pub fn map_heap(size: u64) -> u64 {
    #[cfg(target_arch = "aarch64")]
    {
        return size.min(HEAP_SIZE) & !(PAGE - 1);
    }
    let end = HEAP_BASE + (size.min(HEAP_SIZE) & !(PAGE - 1));
    let mut v = HEAP_BASE;
    while v < end {
        let Some(phys) = crate::mem::pmm::alloc_page() else { break };
        if !map_4k(v, phys, RW | NX) {
            crate::mem::pmm::free_page(phys);
            break;
        }
        v += PAGE;
    }
    v - HEAP_BASE
}

/// Back `size` bytes at `virt` with freshly allocated, zeroed 4 KiB pages
/// (read/write, no-execute).  The PMM is checked up front, with a margin kept
/// for page tables and other users: when it cannot cover the whole region
/// nothing is mapped and 0 is returned.  Returns the number of bytes mapped.
pub fn map_region(virt: u64, size: u64) -> u64 {
    #[cfg(target_arch = "aarch64")]
    {
        // The linker reserves this identity-mapped RAM window for the
        // framebuffer back buffer. Other dynamic mappings need ARM64 page
        // tables, which are not part of this MMU-off boot path.
        const BACK_START: u64 = 0x4400_0000;
        const BACK_END: u64 = 0x4500_0000;
        if virt >= BACK_START && virt.checked_add(size).is_some_and(|end| end <= BACK_END) {
            return size.div_ceil(PAGE) * PAGE;
        }
        return 0;
    }
    let pages = size.div_ceil(PAGE);
    let free = crate::mem::pmm::free_pages_for(pages + 256 + pages / 512);
    // Keep 1 MiB + the page-table pages we may need for ourselves.
    if !READY.load(Ordering::Acquire) || virt & (PAGE - 1) != 0 || free < pages + 256 + pages / 512 {
        return 0;
    }
    for i in 0..pages {
        let Some(phys) = crate::mem::pmm::alloc_page() else { return 0 };
        if !map_4k(virt + i * PAGE, phys, RW | NX) {
            crate::mem::pmm::free_page(phys);
            return 0;
        }
    }
    pages * PAGE
}

#[allow(dead_code)]
pub fn direct_ready() -> bool {
    READY.load(Ordering::Acquire)
}

/// Virtual address of a physical page through the direct map.
#[allow(dead_code)]
pub fn phys_to_virt(phys: u64) -> u64 {
    DIRECT_MAP_BASE + phys
}

/// Kernel virtual address through which physical address `phys` can be
/// accessed: the identity map below 4 GiB, the direct map above (RAM only).
/// None when the address is not reachable.
pub fn phys_access(phys: u64) -> Option<u64> {
    if phys < (1 << 32) {
        return Some(phys);
    }
    if READY.load(Ordering::Acquire) && phys < crate::mem::pmm::stats_snapshot().top {
        return Some(DIRECT_MAP_BASE + phys);
    }
    None
}

/// Window for device registers that live above the 4 GiB identity map (the
/// 64-bit BARs of NVMe / xHCI controllers on firmware that places them high).
/// PDPT slot 511 of the kernel PML4 slot: free (the image, heap and back
/// buffer all sit in PDPT slots below it), and shared by every address space.
const MMIO_BASE: u64 = 0xFFFF_FFFF_C000_0000;
const MMIO_END: u64 = 0xFFFF_FFFF_E000_0000; // 512 MiB
static MMIO_NEXT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(MMIO_BASE);
/// Page-cache disable + write-through: PAT index 3, strong uncacheable (only
/// PAT entry 1 is ever reprogrammed, see `enable_pat_wc`).
const PCD: u64 = 0x10;

/// Kernel virtual address through which the `len` bytes of device registers
/// at physical `phys` can be accessed, uncached.  Below 4 GiB that is the
/// identity map; above it, a fresh mapping in the MMIO window.  Mappings are
/// never torn down (drivers map their BARs once, at boot).  None when the
/// window is exhausted, the tables are not up, or a page cannot be mapped.
pub fn map_mmio(phys: u64, len: u64) -> Option<u64> {
    let end = phys.checked_add(len)?;
    if end <= (1 << 32) {
        return Some(phys);
    }
    if !READY.load(Ordering::Acquire) {
        return None;
    }
    let off = phys & (PAGE - 1);
    let pages = (off + len).div_ceil(PAGE);
    let _guard = crate::arch::irq::IrqGuard::new();
    let va = MMIO_NEXT.fetch_add(pages * PAGE, Ordering::Relaxed);
    if va + pages * PAGE > MMIO_END {
        return None;
    }
    for i in 0..pages {
        if !map_4k(va + i * PAGE, (phys - off) + i * PAGE, RW | PCD | PWT | NX) {
            return None;
        }
    }
    Some(va + off)
}

pub fn pages_mapped() -> u64 {
    // SAFETY: read-only counter.
    unsafe { PAGES_MAPPED }
}

// ============================================================================
// User address spaces (phase 2)
// ============================================================================

/// Physical address of the kernel's own PML4 (0 before `init`).
pub fn kernel_cr3() -> u64 {
    // SAFETY: scalar read of a static written once at boot.
    unsafe { PML4 }
}

/// Switch back to the kernel's own page tables.
pub fn activate_kernel() {
    let pml4 = kernel_cr3();
    if pml4 != 0 {
        // SAFETY: the kernel tables map the running code, stacks and heap.
        unsafe { crate::arch::mmu::set_root(pml4) };
    }
}

fn current_cr3() -> u64 {
    // SAFETY: plain register read.
    crate::arch::mmu::root() & PHYS_MASK
}

/// True when PML4 slot `i` is owned by the kernel (shared, never user-mapped).
fn slot_is_kernel(i: usize) -> bool {
    // SAFETY: bitmap written once at the end of `init`.
    i >= 256 || unsafe { (KERNEL_SLOTS[i / 64] >> (i % 64)) & 1 != 0 }
}

/// Walk one level of a user table, creating the next table with U/S set.
/// Returns None when a huge page blocks the walk or allocation failed.
unsafe fn walk_user(table: u64, idx: usize) -> Option<u64> {
    let e = tr_live(table, idx);
    if e & P == 0 {
        let t = crate::mem::reclaim::alloc_frame()?;
        tw_live(table, idx, t | P | RW | US);
        Some(t)
    } else if e & PS != 0 {
        None
    } else {
        Some(e & PHYS_MASK)
    }
}

/// Free a page-table subtree and every leaf page below it.  `level` is the
/// level of `table` itself (3 = PDPT, 2 = PD, 1 = PT whose entries are the
/// user's own pages).  Leaves shared with another address space (phase 2.5
/// fork / copy-on-write) only drop their refcount.
unsafe fn free_tree(table: u64, level: u32) {
    for i in 0..512usize {
        let e = tr_live(table, i);
        if level == 1 {
            // A leaf that left for swap never comes back to a dying space:
            // release its slot, or swap space leaks on exit.  Present leaves
            // drop their COW refcount and the frame with it.
            if e & P == 0 {
                if let Some(s) = crate::mem::swap::decode_pte(e) {
                    crate::mem::swap::slot_free(s);
                }
                continue;
            }
            if crate::mem::cow::release(e & PHYS_MASK) {
                crate::mem::pmm::free_page(e & PHYS_MASK);
            }
            continue;
        }
        if e & P == 0 {
            continue;
        }
        let child = e & PHYS_MASK;
        if e & PS == 0 {
            free_tree(child, level - 1);
        }
    }
    crate::mem::pmm::free_page(table);
}

/// `len` bytes at `virt` lie entirely inside user space.
fn user_range_ok(virt: u64, len: usize) -> bool {
    len == 0
        || (virt >= USER_BASE
            && virt.checked_add(len as u64).map_or(false, |end| end <= USER_END))
}

/// One process's page tables.  The kernel half is shared with the kernel
/// PML4, the user half is private and freed on drop.
///
/// Threads (phase 4.2, CLONE_VM) share one tree through several handles:
/// `share` hands out another `AddressSpace` on the same PML4, `refs` counts
/// the handles, and only the last one dropped frees the user half.  Every
/// mapping operation works on the tables themselves, so any handle serves
/// (the kernel is not preemptible and runs on one CPU: the counter needs no
/// atomics, the same rule the shared file descriptions follow).
pub struct AddressSpace {
    pml4: u64,
    refs: alloc::rc::Rc<()>,
    /// The lazy-region bookkeeping (mem/vma.rs): what the demand-page fault
    /// handler, `mprotect` and the sweeper consult.  Threads (CLONE_VM)
    /// share one list, `fork` gives the child a snapshot copy.
    vm: alloc::rc::Rc<core::cell::RefCell<crate::mem::vma::VmaList>>,
}

impl AddressSpace {
    /// New address space: kernel mappings shared, user half empty.
    pub fn new() -> Option<AddressSpace> {
        let kpml4 = kernel_cr3();
        if kpml4 == 0 {
            return None;
        }
        let pml4 = crate::mem::reclaim::alloc_frame()?;
        // SAFETY: both tables are reached through the direct map; the new
        // one is exclusively ours.
        unsafe {
            for i in 0..512usize {
                if slot_is_kernel(i) {
                    let e = tr_live(kpml4, i);
                    if e & P != 0 {
                        tw_live(pml4, i, e);
                    }
                }
            }
        }
        Some(AddressSpace {
            pml4,
            refs: alloc::rc::Rc::new(()),
            vm: alloc::rc::Rc::new(core::cell::RefCell::new(crate::mem::vma::VmaList::new())),
        })
    }

    /// Another handle on the same page tables (CLONE_VM).  The tree is freed
    /// when the last handle goes away; the VMA list is shared with it.
    pub fn share(&self) -> AddressSpace {
        AddressSpace { pml4: self.pml4, refs: self.refs.clone(), vm: self.vm.clone() }
    }

    // ---- the lazy-region list (mem/vma.rs) -------------------------------

    /// The VMA covering `addr`, if a reservation vouches for it.
    pub fn vm_find(&self, addr: u64) -> Option<crate::mem::vma::Vma> {
        self.vm.borrow().find(addr)
    }

    /// Does any reservation overlap `[start, start + len)`?  (Placement.)
    pub fn vm_overlaps(&self, start: u64, len: u64) -> bool {
        self.vm.borrow().overlaps(start, len)
    }

    /// Is every page of `[start, end)` either present or reserved?
    pub fn vm_covered(&self, start: u64, end: u64) -> bool {
        self.vm.borrow().covered(start, end)
    }

    /// Record a reservation (lazy allocation: no PTEs, no frames).
    pub fn vm_insert(&self, v: crate::mem::vma::Vma) {
        self.vm.borrow_mut().insert(v)
    }

    /// Drop the reservations covering `[start, end)` (munmap / MAP_FIXED /
    /// a shrinking brk).
    pub fn vm_remove_range(&self, start: u64, end: u64) {
        self.vm.borrow_mut().remove_range(start, end)
    }

    /// Re-protect the reserved regions of `[start, end)`; a `PROT_NONE`
    /// reservation becomes anonymous (its pages start faulting in).
    /// False when the range is not fully covered.
    pub fn vm_set_prot(&self, start: u64, end: u64, w: bool, x: bool, none: bool) {
        self.vm.borrow_mut().set_prot(start, end, w, x, none)
    }

    /// `mlock` / `munlock`: reclaim-immunity of the covered regions.
    pub fn vm_set_locked(&self, start: u64, end: u64, locked: bool) {
        self.vm.borrow_mut().set_locked(start, end, locked)
    }

    /// Reserved (virtual) pages of the lazy regions.
    pub fn vm_reserved_pages(&self) -> u64 {
        self.vm.borrow().reserved_pages()
    }

    pub fn vm_is_empty(&self) -> bool {
        self.vm.borrow().is_empty()
    }

    /// Snapshot the VMA reservations (procfs /proc/<pid>/maps).
    pub fn vm_snapshot(&self) -> alloc::vec::Vec<crate::mem::vma::Vma> {
        self.vm.borrow().iter().copied().collect()
    }


    /// True when these are the live page tables (the running CR3): only
    /// then does a rewritten leaf PTE need an `invlpg`.
    pub fn is_active(&self) -> bool {
        current_cr3() == self.pml4
    }

    /// The leaf PTE of `virt` *as stored*, present or not: the slot's kernel
    /// alias and its value.  None when an intermediate level is missing, a
    /// huge page blocks the walk, or the leaf table itself is absent.  This
    /// is how the demand service reads swap entries and the sweeper walks
    /// pages that are not resident.
    pub fn pte_raw(&self, virt: u64) -> Option<(u64, u64)> {
        if !user_range_ok(virt, 1) {
            return None;
        }
        let i4 = ((virt >> 39) & 0x1FF) as usize;
        if slot_is_kernel(i4) {
            return None;
        }
        let i3 = ((virt >> 30) & 0x1FF) as usize;
        let i2 = ((virt >> 21) & 0x1FF) as usize;
        let i1 = ((virt >> 12) & 0x1FF) as usize;
        // SAFETY: read-only walk through the direct map.
        unsafe {
            let e = tr_live(self.pml4, i4);
            if e & P == 0 {
                return None;
            }
            let e = tr_live(e & PHYS_MASK, i3);
            if e & P == 0 || e & PS != 0 {
                return None;
            }
            let e = tr_live(e & PHYS_MASK, i2);
            if e & P == 0 || e & PS != 0 {
                return None;
            }
            let pt = e & PHYS_MASK;
            let e = tr_live(pt, i1);
            Some((DIRECT_MAP_BASE + pt + i1 as u64 * 8, e))
        }
    }

    /// Rewrite a leaf PTE (the sweeper turning a resident page into a swap
    /// entry, or clearing its accessed bit).  Flushes the TLB only when
    /// this space is the live one -- a CR3 switch flushes everything else.
    ///
    /// # Safety
    /// `slot_addr` must come from `pte_raw` / `scan_user_leaves` of this
    /// space; interrupts masked (single CPU, no racing edits).
    pub unsafe fn set_pte_raw(&self, virt: u64, slot_addr: u64, val: u64) {
        // SAFETY: the slot points into a live table of this space.
        unsafe { (slot_addr as *mut u64).write_volatile(val) };
        if self.is_active() {
            // SAFETY: the stale translation may sit in the current TLB.
            unsafe { crate::arch::mmu::flush_page(virt & !(PAGE - 1)) };
        }
    }

    /// Walk every user leaf PTE of this space, present or swapped-out.
    /// The callback gets (virtual address, PTE value, slot address) and
    /// returns false to stop early.  Read-only over the tables; anything
    /// the callback writes goes through `set_pte_raw`.
    pub fn scan_user_leaves(&self, mut f: impl FnMut(u64, u64, u64) -> bool) {
        // SAFETY: read-only walk through the direct map; the callback is
        // IRQ-masked single-CPU code (the sweeper / unswap paths).
        unsafe {
            for i4 in 0..256usize {
                if slot_is_kernel(i4) {
                    continue;
                }
                let e4 = tr_live(self.pml4, i4);
                if e4 & P == 0 {
                    continue;
                }
                let pdpt = e4 & PHYS_MASK;
                for i3 in 0..512usize {
                    let e3 = tr_live(pdpt, i3);
                    if e3 & P == 0 || e3 & PS != 0 {
                        continue;
                    }
                    let pd = e3 & PHYS_MASK;
                    for i2 in 0..512usize {
                        let e2 = tr_live(pd, i2);
                        if e2 & P == 0 || e2 & PS != 0 {
                            continue;
                        }
                        let pt = e2 & PHYS_MASK;
                        for i1 in 0..512usize {
                            let e1 = tr_live(pt, i1);
                            if e1 & P == 0 && e1 & crate::mem::swap::SWP == 0 {
                                continue; // nothing recorded here
                            }
                            let va = ((i4 as u64) << 39)
                                | ((i3 as u64) << 30)
                                | ((i2 as u64) << 21)
                                | ((i1 as u64) << 12);
                            if !f(va, e1, DIRECT_MAP_BASE + pt + i1 as u64 * 8) {
                                return;
                            }
                        }
                    }
                }
            }
        }
    }

    /// The last step of `fork`: the parent's swapped-out pages, which the
    /// clone of the present ones skipped.  The child gets each in a frame of
    /// its own, the parent's stay in swap.  Reading them back beforehand
    /// would not do: making room for one page may evict another.  Here none
    /// can leave any more, every present page has two owners.
    fn clone_swapped(&self, child: &mut AddressSpace) -> bool {
        let mut swapped: alloc::vec::Vec<(u64, u32)> = alloc::vec::Vec::new();
        self.scan_user_leaves(|va, pte, _slot| {
            // On a present entry bit 9 is the COW marker (decode_pte checks).
            if let Some(s) = crate::mem::swap::decode_pte(pte) {
                swapped.push((va, s));
            }
            true
        });
        for (va, slot) in swapped {
            let Some(phys) = crate::mem::reclaim::alloc_frame() else { return false };
            let (w, x) = self.vm_find(va).map_or((true, false), |v| (v.w, v.x));
            if !crate::mem::swap::read_page(slot, phys) || !child.map_page(va, phys, w, x) {
                crate::mem::pmm::free_page(phys);
                return false;
            }
        }
        true
    }

    /// Value to load into CR3.
    #[allow(dead_code)] // the scheduler switches through `activate`
    pub fn cr3(&self) -> u64 {
        self.pml4
    }

    /// Make these the live page tables.
    ///
    /// # Safety
    /// The kernel half must be shared (it always is), so the running code
    /// stays mapped; callers switch CR3 on purpose.
    pub unsafe fn activate(&self) {
        crate::arch::mmu::set_root(self.pml4);
    }

    /// True when the kernel half (identity map and kernel image) is shared
    /// with the kernel's own PML4.
    pub fn shares_kernel(&self) -> bool {
        let kpml4 = kernel_cr3();
        // SAFETY: read-only walks through the direct map.
        unsafe {
            (0..512usize)
                .filter(|&i| slot_is_kernel(i))
                .all(|i| tr_live(kpml4, i) == tr_live(self.pml4, i))
        }
    }

    /// Identity of this address space for cross-syscall bookkeeping (the
    /// futex waiter table, phase 3.2): the PML4's physical address.  Two
    /// processes share futex queues exactly when they share tables -- which
    /// after a `fork` they do not (the child waits on its own COW copy),
    /// the same rule Linux's per-mm queues follow.
    pub fn id(&self) -> u64 {
        self.pml4
    }

    /// Map the physical page `phys` at `virt` for user access.  `w`: writable,
    /// `x`: executable.  Fails if `virt` is outside user space, unaligned, in
    /// a kernel-owned slot, already mapped, or out of memory.
    pub fn map_page(&mut self, virt: u64, phys: u64, w: bool, x: bool) -> bool {
        self.map_page_flags(virt, phys, w, x, 0)
    }

    /// Map a frame that something else owns (a GEM object) as a shared,
    /// non-COW page: the caller has already `cow::track`ed the frame, and
    /// `unmap` / address-space teardown drop that reference again.
    pub fn map_page_shared(&mut self, virt: u64, phys: u64, w: bool) -> bool {
        self.map_page_flags(virt, phys, w, false, SHARED)
    }

    /// Map a page of the file cache (mem/filemap.rs) for a private mapping:
    /// the caller has `cow::track`ed the frame, `w` means "copy on the first
    /// write", so the cached page itself never changes.
    pub fn map_page_private(&mut self, virt: u64, phys: u64, w: bool, x: bool) -> bool {
        self.map_page_flags(virt, phys, false, x, if w { COW } else { 0 })
    }

    fn map_page_flags(&mut self, virt: u64, phys: u64, w: bool, x: bool, extra: u64) -> bool {
        if virt & (PAGE - 1) != 0 || phys & (PAGE - 1) != 0 || !user_range_ok(virt, PAGE as usize) {
            return false;
        }
        let i4 = ((virt >> 39) & 0x1FF) as usize;
        if slot_is_kernel(i4) {
            return false;
        }
        let i3 = ((virt >> 30) & 0x1FF) as usize;
        let i2 = ((virt >> 21) & 0x1FF) as usize;
        let i1 = ((virt >> 12) & 0x1FF) as usize;
        // SAFETY: table walks through the direct map on tables we own.
        unsafe {
            let Some(pdpt) = walk_user(self.pml4, i4) else { return false };
            let Some(pd) = walk_user(pdpt, i3) else { return false };
            let Some(pt) = walk_user(pd, i2) else { return false };
            if tr_live(pt, i1) & P != 0 {
                return false;
            }
            let mut f = P | US | extra;
            if w {
                f |= RW;
            }
            if !x {
                f |= NX;
            }
            tw_live(pt, i1, phys | f);
        }
        true
    }

    /// Allocate pages covering `[virt, virt + len)` and map them `PROT_NONE`:
    /// present but supervisor-only (U/S clear, NX set), so any user access
    /// faults into the SIGSEGV path.  This is the loader / allocator
    /// reservation idiom -- mlibc's `ld.so` reserves the span a shared object
    /// will occupy with an anonymous `mmap(NULL, len, PROT_NONE, ...)` before
    /// mapping its segments `MAP_FIXED` over the reservation, and the libc's
    /// own allocator guards its arenas the same way.  Real frames back the
    /// entries (nothing else records that the range is taken: the first-fit
    /// `mmap`, `munmap` and `fork` all read the PTEs), and `mprotect` can
    /// upgrade them later because the entries are present.  (Phase 6 made
    /// anonymous `PROT_NONE` reservations fully lazy -- a VMA in mem/vma.rs,
    /// no PTEs at all -- so no caller is left; it stays for the record.)
    #[allow(dead_code)]
    pub fn alloc_map_none(&mut self, virt: u64, len: u64) -> bool {
        let start = virt & !(PAGE - 1);
        let Some(end) = virt.checked_add(len).and_then(|e| e.checked_add(PAGE - 1)) else {
            return false;
        };
        let end = end & !(PAGE - 1);
        let mut v = start;
        while v < end {
            let Some(phys) = crate::mem::reclaim::alloc_frame() else { return false };
            if !self.map_page_none(v, phys) {
                crate::mem::pmm::free_page(phys);
                return false;
            }
            v += PAGE;
        }
        true
    }

    /// `alloc_map`'s `PROT_NONE` sibling: same placement rules, but the entry
    /// carries no U/S -- the page belongs to the address space and no ring-3
    /// code may touch it.
    fn map_page_none(&mut self, virt: u64, phys: u64) -> bool {
        if virt & (PAGE - 1) != 0 || phys & (PAGE - 1) != 0 || !user_range_ok(virt, PAGE as usize) {
            return false;
        }
        let i4 = ((virt >> 39) & 0x1FF) as usize;
        if slot_is_kernel(i4) {
            return false;
        }
        let i3 = ((virt >> 30) & 0x1FF) as usize;
        let i2 = ((virt >> 21) & 0x1FF) as usize;
        let i1 = ((virt >> 12) & 0x1FF) as usize;
        // SAFETY: table walks through the direct map on tables we own.
        unsafe {
            let Some(pdpt) = walk_user(self.pml4, i4) else { return false };
            let Some(pd) = walk_user(pdpt, i3) else { return false };
            let Some(pt) = walk_user(pd, i2) else { return false };
            if tr_live(pt, i1) & P != 0 {
                return false;
            }
            // P | NX, no RW, no US: present, not writable, not even user.
            tw_live(pt, i1, phys | P | NX);
        }
        true
    }

    /// Allocate zeroed pages covering `[virt, virt + len)` and map them.
    /// The pages belong to the address space and are freed with it.
    pub fn alloc_map(&mut self, virt: u64, len: u64, w: bool, x: bool) -> bool {
        let start = virt & !(PAGE - 1);
        let Some(end) = virt.checked_add(len).and_then(|e| e.checked_add(PAGE - 1)) else {
            return false;
        };
        let end = end & !(PAGE - 1);
        let mut v = start;
        while v < end {
            let Some(phys) = crate::mem::reclaim::alloc_frame() else { return false };
            if !self.map_page(v, phys, w, x) {
                crate::mem::pmm::free_page(phys);
                return false;
            }
            v += PAGE;
        }
        true
    }

    /// Physical address behind a user byte and whether the page is writable.
    /// None for anything that is not a present user-accessible page.
    pub fn translate(&self, virt: u64) -> Option<(u64, bool)> {
        if !user_range_ok(virt, 1) {
            return None;
        }
        let i4 = ((virt >> 39) & 0x1FF) as usize;
        if slot_is_kernel(i4) {
            return None;
        }
        let i3 = ((virt >> 30) & 0x1FF) as usize;
        let i2 = ((virt >> 21) & 0x1FF) as usize;
        let i1 = ((virt >> 12) & 0x1FF) as usize;
        // SAFETY: read-only walk through the direct map.
        unsafe {
            let e = tr_live(self.pml4, i4);
            if e & P == 0 {
                return None;
            }
            let e = tr_live(e & PHYS_MASK, i3);
            if e & P == 0 || e & PS != 0 {
                return None;
            }
            let e = tr_live(e & PHYS_MASK, i2);
            if e & P == 0 || e & PS != 0 {
                return None;
            }
            let e = tr_live(e & PHYS_MASK, i1);
            if e & P == 0 || e & US == 0 {
                return None;
            }
            Some(((e & PHYS_MASK) | (virt & (PAGE - 1)), e & RW != 0))
        }
    }

    /// Bring a swapped-out page of this space back into RAM (phase 6): the
    /// kernel's own access paths (`read` / `write`) walk the tables and
    /// would otherwise answer -EFAULT for a page the sweeper put in swap
    /// while the syscall was running.  A raw PTE rewrite, the same shape
    /// `handle_cow_fault` uses, so it works from a `&self` handle; the
    /// permissions come from the page's VMA.
    fn swap_in_raw(&self, virt: u64) -> bool {
        let Some((slot_a, pte)) = self.pte_raw(virt) else { return false };
        if pte & P != 0 {
            return false; // present, but the walk above already said no
        }
        let Some(s) = crate::mem::swap::decode_pte(pte) else { return false };
        let Some(phys) = crate::mem::reclaim::alloc_frame() else { return false };
        if !crate::mem::swap::read_page(s, phys) {
            crate::mem::pmm::free_page(phys);
            return false;
        }
        let v = self.vm_find(virt);
        if v.map_or(false, |v| v.kind == crate::mem::vma::VmaKind::None) {
            return false; // PROT_NONE: the kernel may not touch it either
        }
        let (w, x) = v.map_or((true, false), |v| (v.w, v.x));
        let mut f = P | US;
        if w {
            f |= RW;
        }
        if !x {
            f |= NX;
        }
        // SAFETY: a leaf slot of this space, read a moment ago.
        unsafe { (slot_a as *mut u64).write_volatile(phys | f) };
        if self.is_active() {
            // SAFETY: the stale (not-present) translation may be cached.
            unsafe { crate::arch::mmu::flush_page(virt & !(PAGE - 1)) };
        }
        crate::mem::swap::slot_free(s);
        crate::mem::swap::note_swap_in();
        // Charge the running process when it owns this space (a syscall of
        // its own just faulted the page in -- a major fault, like ring 3's).
        if let Some(cur) = crate::user::process::current() {
            if cur.aspace.as_ref().map_or(false, |a| a.cr3() == self.pml4) {
                cur.rss_pages += 1;
                cur.swap_pages = cur.swap_pages.saturating_sub(1);
                cur.fault_maj += 1;
            }
        }
        true
    }

    /// First touch of a lazily-allocated anonymous page, from the kernel's
    /// own access paths (`read` / `write`, phase 6 regression fix): the
    /// buffers a syscall fills -- stdio's `read` buffer in `cat`, gcc's
    /// include-file buffer -- live in anonymous VMAs and, since demand
    /// paging, are not backed by a frame until the first touch.  When that
    /// first touch is the syscall itself (the program never wrote the
    /// buffer), there is no ring-3 fault to do the fill: `swap_in_raw`
    /// finds no swap entry, `translate` stays None, and every `read` into
    /// such a buffer answered -EFAULT.  This is the `&self` shape of
    /// `demand_fill` (mem/demand.rs): the VMA must vouch for the page, the
    /// frame comes from reclaim (zeroed by the PMM), the PTE is written raw
    /// with the VMA's rights, and the running process -- which owns the
    /// space a syscall of its own is walking -- is charged a minor fault.
    /// Not for swap entries (`swap_in_raw`'s job), present pages (someone
    /// else's mapping), or `PROT_NONE` reservations (the program's bug).
    fn lazy_fill_raw(&self, virt: u64) -> bool {
        if !user_range_ok(virt, 1) {
            return false;
        }
        let Some(v) = self.vm_find(virt) else { return false };
        if v.kind != crate::mem::vma::VmaKind::Anon || v.locked {
            return false;
        }
        // Present pages are not ours to fill; a swap entry belongs to
        // `swap_in_raw`; only a zero entry (or a missing leaf) is lazy.
        if let Some((_, pte)) = self.pte_raw(virt) {
            if pte & P != 0 || crate::mem::swap::decode_pte(pte).is_some() {
                return false;
            }
        }
        let Some(phys) = crate::mem::reclaim::alloc_frame() else { return false };
        // SAFETY: a raw walk of this space's own tables through the direct
        // map, the same access `swap_in_raw` and `map_page_flags` make.
        let mapped = unsafe {
            let i4 = ((virt >> 39) & 0x1FF) as usize;
            if slot_is_kernel(i4) {
                None
            } else {
                let i3 = ((virt >> 30) & 0x1FF) as usize;
                let i2 = ((virt >> 21) & 0x1FF) as usize;
                let i1 = ((virt >> 12) & 0x1FF) as usize;
                // down to the leaf table, not through the leaf
                walk_user(self.pml4, i4).and_then(|t| walk_user(t, i3)).and_then(|t| walk_user(t, i2)).map(|pt| (pt, i1))
            }
        };
        let Some((pt, i1)) = mapped else {
            crate::mem::pmm::free_page(phys);
            return false;
        };
        if unsafe { tr_live(pt, i1) } & P != 0 {
            // Someone mapped it while we were allocating: keep the frame.
            crate::mem::pmm::free_page(phys);
            return false;
        }
        let mut f = P | US;
        if v.w {
            f |= RW;
        }
        if !v.x {
            f |= NX;
        }
        // SAFETY: a leaf slot of this space, checked absent just above.
        unsafe { tw_live(pt, i1, phys | f) };
        if self.is_active() {
            // SAFETY: the stale not-present translation may be cached.
            unsafe { crate::arch::mmu::flush_page(virt & !(PAGE - 1)) };
        }
        // Charge the running process when it owns this space (a syscall of
        // its own just touched the page -- a minor fault, like ring 3's).
        if let Some(cur) = crate::user::process::current() {
            if cur.aspace.as_ref().map_or(false, |a| a.cr3() == self.pml4) {
                cur.rss_pages += 1;
                cur.fault_min += 1;
            }
        }
        true
    }

    /// Copy user memory into `buf` by walking this address space's tables
    /// (the kernel never dereferences a user pointer directly).  A page the
    /// sweeper swapped out mid-syscall is faulted back in on the way; a
    /// lazily-allocated anonymous page the program never touched is filled
    /// here (its first touch is this very syscall).
    pub fn read(&self, virt: u64, buf: &mut [u8]) -> bool {
        if !user_range_ok(virt, buf.len()) {
            return false;
        }
        let mut done = 0usize;
        while done < buf.len() {
            let va = virt + done as u64;
            let mut phys = self.translate(va);
            if phys.is_none() {
                // Not present: a swap entry is worth one fault-in, an
                // untouched lazy anonymous page one demand fill.
                if !self.swap_in_raw(va) && !self.lazy_fill_raw(va) {
                    return false;
                }
                phys = self.translate(va);
            }
            let Some((phys, _)) = phys else { return false };
            let Some(k) = phys_access(phys) else { return false };
            let off = (va & (PAGE - 1)) as usize;
            let n = (PAGE as usize - off).min(buf.len() - done);
            // SAFETY: `k` is the kernel alias of a present page and the copy
            // stays inside it.
            unsafe { core::ptr::copy_nonoverlapping(k as *const u8, buf.as_mut_ptr().add(done), n) };
            done += n;
        }
        true
    }

    /// Copy `data` into user memory.  Without `force`, every page must be
    /// user-writable (what a syscall may do for the user); with `force` the
    /// write ignores the user permission bits (what the loader does to fill
    /// a read-only code page).  Swapped-out pages are faulted back in.
    pub fn write(&self, virt: u64, data: &[u8], force: bool) -> bool {
        if !user_range_ok(virt, data.len()) {
            return false;
        }
        let mut done = 0usize;
        while done < data.len() {
            let va = virt + done as u64;
            let mut hit = self.translate(va);
            if hit.is_none() {
                // Not present: a swap entry is worth one fault-in, an
                // untouched lazy anonymous page one demand fill.
                if !self.swap_in_raw(va) && !self.lazy_fill_raw(va) {
                    return false;
                }
                hit = self.translate(va);
            }
            let Some((mut phys, writable)) = hit else { return false };
            if !writable && !force {
                // The page may be a copy-on-write leaf left by fork (or a
                // lazily-filled anonymous page): resolve it here, page by
                // page, so a buffer that crosses a page boundary does not
                // fail on its second page after the first was already
                // written.  A genuinely read-only mapping still fails.
                if !self.ensure_writable(va) {
                    return false;
                }
                match self.translate(va) {
                    Some((p, true)) => phys = p,
                    _ => return false,
                }
            }
            if !writable && force {
                // The loader patching a read-only page: never one that the
                // file cache or a fork sibling also maps.
                if !self.unshare(va) {
                    return false;
                }
                match self.translate(va) {
                    Some((p, _)) => phys = p,
                    None => return false,
                }
            }
            let Some(k) = phys_access(phys) else { return false };
            let off = (va & (PAGE - 1)) as usize;
            let n = (PAGE as usize - off).min(data.len() - done);
            // SAFETY: as in `read`.
            unsafe { core::ptr::copy_nonoverlapping(data.as_ptr().add(done), k as *mut u8, n) };
            done += n;
        }
        true
    }

    // ---- copy-on-write (phase 2.5) ---------------------------------------

    /// Resolve copy-on-write at `virt` (when the page is a shared COW leaf)
    /// and report whether the page is writable afterwards.  This is how the
    /// kernel writes into user memory that a fork may have turned read-only
    /// (the wait status word, the signal delivery frames) -- without it, a
    /// plain `write` on a COW page would either fail (it must not) or
    /// bypass the copy (it must never: the sibling would see the change).
    ///
    /// # Safety
    /// Must run in the owning process's context (its CR3 live, interrupts
    /// masked): `handle_cow_fault` needs the right TLB context for invlpg.
    pub fn ensure_writable(&self, virt: u64) -> bool {
        // Swapped out (a signal frame for a process that slept): back first.
        if self.translate(virt).is_none() {
            let _ = self.swap_in_raw(virt);
        }
        // SAFETY: as the safety contract.
        unsafe {
            let _ = self.handle_cow_fault(virt);
        }
        if matches!(self.translate(virt), Some((_, true))) {
            return true;
        }
        // An absent lazy anonymous page (phase 6): the caller is about to
        // write into a buffer the program never touched -- the wait status
        // word into a lazily-allocated stack slot, a signal frame onto a
        // fresh guard-reservation.  Fill it here; the write below must not
        // answer -EFAULT for memory the VMA vouches for.  A page that is
        // present but read-only is a genuine denial: `lazy_fill_raw` says
        // no and this stays false.
        self.lazy_fill_raw(virt) && matches!(self.translate(virt), Some((_, true)))
    }

    /// Give this space its own copy of the page at `virt` when the frame has
    /// other owners, permissions unchanged.  A MAP_SHARED page stays: its
    /// whole point is that every mapper sees the writes.  False = no memory.
    fn unshare(&self, virt: u64) -> bool {
        let Some(slot) = self.pte_slot(virt) else { return false };
        // SAFETY: the slot of a present leaf of this space.
        let pte = unsafe { (slot as *const u64).read_volatile() };
        let phys = pte & PHYS_MASK;
        if pte & SHARED != 0 || crate::mem::cow::refcount(phys) <= 1 {
            return true;
        }
        let Some(fresh) = crate::mem::reclaim::alloc_frame() else { return false };
        let (Some(src), Some(dst)) = (phys_access(phys), phys_access(fresh)) else {
            crate::mem::pmm::free_page(fresh);
            return false;
        };
        // SAFETY: two kernel aliases of whole, distinct pages; then the leaf
        // read above, with every flag bit kept and one less owner for the
        // old frame.
        unsafe {
            core::ptr::copy_nonoverlapping(src as *const u8, dst as *mut u8, PAGE as usize);
            (slot as *mut u64).write_volatile(fresh | (pte & !PHYS_MASK));
            if crate::mem::cow::release(phys) {
                crate::mem::pmm::free_page(phys);
            }
            if self.is_active() {
                crate::arch::mmu::flush_page(virt & !(PAGE - 1));
            }
        }
        true
    }

    /// Address of the PT entry mapping `virt` (through the direct map), or
    /// None when any level is missing / a huge page is in the way.  Only
    /// *present* leaves report; see `pte_raw` for the absent ones.
    pub fn pte_slot(&self, virt: u64) -> Option<u64> {
        if !user_range_ok(virt, 1) {
            return None;
        }
        let i4 = ((virt >> 39) & 0x1FF) as usize;
        if slot_is_kernel(i4) {
            return None;
        }
        let i3 = ((virt >> 30) & 0x1FF) as usize;
        let i2 = ((virt >> 21) & 0x1FF) as usize;
        let i1 = ((virt >> 12) & 0x1FF) as usize;
        // SAFETY: read-only walk through the direct map.
        unsafe {
            let e = tr_live(self.pml4, i4);
            if e & P == 0 {
                return None;
            }
            let e = tr_live(e & PHYS_MASK, i3);
            if e & P == 0 || e & PS != 0 {
                return None;
            }
            let e = tr_live(e & PHYS_MASK, i2);
            if e & P == 0 || e & PS != 0 {
                return None;
            }
            let pt = e & PHYS_MASK;
            if tr_live(pt, i1) & P == 0 {
                return None;
            }
            Some(DIRECT_MAP_BASE + pt + i1 as u64 * 8)
        }
    }

    /// Duplicate the user half for `fork`: every present leaf page is mapped
    /// at the same virtual address into a fresh PML4.  Pages that were
    /// writable become read-only + COW in *both* spaces (each side copies on
    /// its first write); pages that were already read-only (code, rodata) are
    /// shared as is -- every shared leaf gets a refcount, so whichever space
    /// dies first only drops the count.  The intermediate tables are fresh
    /// allocations (walk_user creates them on the child's path).
    ///
    /// On a partial failure the freshly built child tables are dropped by
    /// RAII and the caller stays valid: parent pages already turned read-only
    /// keep their COW bit, but with no other owner the next write fault
    /// simply re-arms RW (see `handle_cow_fault`), so no rollback is needed.
    ///
    /// The caller runs in the parent's context; the TLB entries of the pages
    /// turned read-only are flushed before returning (CR3 reload).
    pub fn fork_cow(&mut self) -> Option<AddressSpace> {
        let mut child = AddressSpace::new()?;
        // The child inherits the lazy-region reservations (mem/vma.rs): a
        // snapshot copy, so the parent's later mmaps never leak into it.
        child.vm = alloc::rc::Rc::new(core::cell::RefCell::new(self.vm.borrow().clone()));
        // SAFETY: both trees are reached through the direct map; the child is
        // exclusively ours until we return it, the parent is only mutated at
        // its leaf entries.
        unsafe {
            let mut ok = true;
            for i in 0..256usize {
                if slot_is_kernel(i) {
                    continue;
                }
                let e = tr_live(self.pml4, i);
                if e & P == 0 {
                    continue;
                }
                match walk_user(child.pml4, i) {
                    Some(sub) => {
                        if !fork_tree(e & PHYS_MASK, sub, 3) {
                            ok = false;
                            break;
                        }
                    }
                    None => {
                        ok = false;
                        break;
                    }
                }
            }
            if !ok {
                return None;
            }
            // The parent's PTEs changed: drop the stale writable entries.
            let cr3 = crate::arch::mmu::root();
            crate::arch::mmu::set_root(cr3);
        }
        if !self.clone_swapped(&mut child) {
            return None;
        }
        Some(child)
    }

    /// Resolve a write #PF on a COW page of the *currently running* address
    /// space (the faulting process's tables must be the live ones).  Returns
    /// true when handled -- the faulting store re-executes -- and false when
    /// `cr2` is not a copy-on-write page (a genuine protection violation).
    ///
    /// # Safety
    /// Interrupts masked (interrupt-gate #PF path); called with the faulting
    /// process's CR3 active so the invlpg targets the right PCID context.
    pub unsafe fn handle_cow_fault(&self, cr2: u64) -> bool {
        let Some(slot) = self.pte_slot(cr2) else { return false };
        // SAFETY: the slot points at a present PTE of this address space.
        let pte = unsafe { (slot as *const u64).read_volatile() };
        if pte & P == 0 || pte & COW == 0 {
            return false; // not ours: a real protection fault
        }
        // A page `mprotect`ed read-only or PROT_NONE since the fork keeps its
        // COW bit: the write is then a genuine fault, not a copy.
        if self.vm_find(cr2).map_or(false, |v| !v.w || v.kind == crate::mem::vma::VmaKind::None) {
            return false;
        }
        let phys = pte & PHYS_MASK;
        let va = cr2 & !(PAGE - 1);
        if crate::mem::cow::refcount(phys) <= 1 {
            // No other owner (the sibling died, or the fork failed halfway):
            // the page is exclusively ours again, just make it writable.
            // SAFETY: present leaf slot of this space.
            unsafe { (slot as *mut u64).write_volatile((pte | RW) & !COW) };
        } else {
            // Shared: copy it.  No room -> the caller reports the fault.
            let Some(fresh) = crate::mem::reclaim::alloc_frame() else { return false };
            let (src, dst) = match (phys_access(phys), phys_access(fresh)) {
                (Some(s), Some(d)) => (s, d),
                _ => {
                    crate::mem::pmm::free_page(fresh);
                    return false;
                }
            };
            // SAFETY: both are kernel aliases of whole, distinct pages.
            unsafe { core::ptr::copy_nonoverlapping(src as *const u8, dst as *mut u8, PAGE as usize) };
            // SAFETY: present leaf slot of this space; the new entry keeps
            // the flags (US, NX...) minus COW plus RW.
            unsafe {
                (slot as *mut u64).write_volatile(fresh | ((pte | RW) & !COW & !PHYS_MASK));
                // One less owner for the old page: maybe the last, if making
                // room for the copy ended the other.
                if crate::mem::cow::release(phys) {
                    crate::mem::pmm::free_page(phys);
                }
            }
        }
        // SAFETY: the TLB may hold the old (read-only) entry.
        unsafe { crate::arch::mmu::flush_page(va) };
        true
    }

    /// Map the signal-return trampoline page (r-x, private copy): the 16
    /// bytes of code a handler "returns" into, making the `sigreturn`
    /// syscall.  Fresh address spaces get it from the loader (elf.rs /
    /// usermode.rs); fork children inherit it through the COW clone.
    pub fn map_sigcode(&mut self) -> bool {
        if !self.alloc_map(USER_SIGCODE, PAGE, false, true) {
            return false;
        }
        // mov eax, 12 (SYS_SIGRETURN); syscall; ud2 -- position independent,
        // no relocations, exactly the ABI the dispatch expects.
        const CODE: [u8; 9] = [0xb8, 0x0c, 0x00, 0x00, 0x00, 0x0f, 0x05, 0x0f, 0x0b];
        self.write(USER_SIGCODE, &CODE, true)
    }

    /// Unmap the pages covering `[virt, virt + len)` (phase 3.1: `munmap` /
    /// a shrinking `brk`).  Absent pages inside the range are skipped, so a
    /// partial mapping (an `alloc_map` that ran out of memory halfway)
    /// unmaps cleanly too.  Every *present* leaf is released through the
    /// COW table first: after a fork it may still be shared with a sibling,
    /// in which case only the refcount drops.  True = the range was inside
    /// user space; what an absent page is worth is the caller's business.
    ///
    /// # Safety
    /// Must run in the owning process's context (its CR3 live, interrupts
    /// masked) when the pages may be cached in the TLB: the `invlpg` below
    /// targets the current translation context.
    pub unsafe fn unmap(&mut self, virt: u64, len: u64) -> bool {
        // SAFETY: same contract; the counted variant does the work.
        unsafe { self.unmap_counted(virt, len).0 }
    }

    /// `unmap`, plus what memory accounting wants to know: how many
    /// resident pages were released (the RSS shrinks by that) and how many
    /// swapped-out pages were dropped (their swap slots went with them).
    ///
    /// # Safety
    /// As `unmap`.
    pub unsafe fn unmap_counted(&mut self, virt: u64, len: u64) -> (bool, u64, u64) {
        let start = virt & !(PAGE - 1);
        let Some(end) = virt.checked_add(len).and_then(|e| e.checked_add(PAGE - 1)) else {
            return (false, 0, 0);
        };
        let end = end & !(PAGE - 1);
        if !user_range_ok(start, 1) || !user_range_ok(end.saturating_sub(1), 1) || end < start {
            return (false, 0, 0);
        }
        let mut resident = 0u64;
        let mut swapped = 0u64;
        let mut v = start;
        while v < end {
            // pte_raw sees absent leaves too -- a swapped-out page must
            // release its slot here, or exit would leak swap space.
            if self.pt_absent(v) {
                v = (v | (PT_SPAN - 1)) + 1; // no page table: 2 MiB of nothing
                continue;
            }
            if let Some((slot, pte)) = self.pte_raw(v) {
                // SAFETY: pte_raw only reports leaves of this space.
                unsafe {
                    if pte & P != 0 {
                        let phys = pte & PHYS_MASK;
                        (slot as *mut u64).write_volatile(0);
                        crate::arch::mmu::flush_page(v);
                        if crate::mem::cow::release(phys) {
                            crate::mem::pmm::free_page(phys);
                        }
                        resident += 1;
                    } else if let Some(s) = crate::mem::swap::decode_pte(pte) {
                        (slot as *mut u64).write_volatile(0);
                        crate::mem::swap::slot_free(s);
                        swapped += 1;
                    }
                }
            }
            v += PAGE;
        }
        (true, resident, swapped)
    }

    /// True when no page of `[virt, virt + len)` is mapped -- the free-gap
    /// probe behind `mmap`'s first-fit placement (phase 3.1).  A `PROT_NONE`
    /// reservation (present, but without U/S) counts as mapped: `translate`
    /// only sees user-accessible pages, so the PTE itself is checked.
    pub fn range_free(&self, virt: u64, len: u64) -> bool {
        let Some(end) = virt.checked_add(len) else { return false };
        let mut v = virt & !(PAGE - 1);
        while v < end {
            if self.pte_slot(v).is_some() || self.translate(v).is_some() {
                return false;
            }
            v += PAGE;
        }
        true
    }

    /// The lowest address from `base` on where `len` bytes fit below `limit`:
    /// neither resident pages (the PTEs) nor reservations (the VMAs, which
    /// have no PTEs) in the way.  Each try jumps past the *last* obstacle of
    /// the window, so its cost follows the number of obstacles, not `len`.
    pub fn find_gap(&self, base: u64, len: u64, limit: u64) -> Option<u64> {
        let mut v = base;
        loop {
            let end = v.checked_add(len).filter(|e| *e <= limit)?;
            v = match self.vm.borrow().last_overlap(v, end) {
                Some(e) => e,
                None => match self.last_mapped(v, end) {
                    Some(page) => page + PAGE,
                    None => return Some(v),
                },
            };
        }
    }

    /// The last page of `[start, end)` that has a present entry.
    fn last_mapped(&self, start: u64, end: u64) -> Option<u64> {
        let mut v = end;
        while v > start {
            let page = v - PAGE;
            if self.pt_absent(page) {
                v = page & !(PT_SPAN - 1); // no page table: 2 MiB of nothing
                continue;
            }
            if self.pte_slot(page).is_some() || self.translate(page).is_some() {
                return Some(page);
            }
            v = page;
        }
        None
    }

    /// No page table covers `virt`.
    fn pt_absent(&self, virt: u64) -> bool {
        let i4 = ((virt >> 39) & 0x1FF) as usize;
        if slot_is_kernel(i4) {
            return false;
        }
        // SAFETY: read-only walk through the direct map.
        unsafe {
            let e = tr_live(self.pml4, i4);
            if e & P == 0 {
                return true;
            }
            let e = tr_live(e & PHYS_MASK, ((virt >> 30) & 0x1FF) as usize);
            if e & P == 0 || e & PS != 0 {
                return e & P == 0;
            }
            tr_live(e & PHYS_MASK, ((virt >> 21) & 0x1FF) as usize) & P == 0
        }
    }

    /// `mprotect`'s engine (phase 3.2): change the protection bits of the
    /// pages covering `[virt, virt + len)`.  With `skip_absent` false (the
    /// original contract) every page of the range must be present (false =
    /// -ENOMEM's worth); with `skip_absent` true (the lazy-allocation
    /// contract, phase 6) absent pages of a reservation are skipped -- the
    /// fault handler will map them with the reservation's new protection.
    /// The sigcode page is the caller's business to refuse.  COW-aware:
    /// making a COW page writable resolves the copy first
    /// (`handle_cow_fault`, in the owner's context); making a *shared*
    /// read-only page writable -- a code page a fork sibling also maps,
    /// `cow::refcount > 1` -- copies it, so the sibling never sees the
    /// write.  Clearing write clears RW and COW: a write is then a fault, and
    /// the frame's owner count is enough to copy it if write comes back.  NX
    /// follows `x`.  A mid-range failure (a
    /// copy that cannot be made) can leave the pages before it re-protected
    /// -- the false return tells the caller which end not to trust.
    ///
    /// # Safety
    /// Must run in the owning process's context (its CR3 live, interrupts
    /// masked): `invlpg` targets the live translation context and the COW
    /// resolution resolves through it.
    pub unsafe fn mprotect(&mut self, virt: u64, len: u64, w: bool, x: bool, none: bool, skip_absent: bool) -> bool {
        let start = virt & !(PAGE - 1);
        let Some(end) = virt.checked_add(len).and_then(|e| e.checked_add(PAGE - 1)) else {
            return false;
        };
        let end = end & !(PAGE - 1);
        if !user_range_ok(start, 1) || !user_range_ok(end.saturating_sub(1), 1) || end < start {
            return false;
        }
        // Pass 1: the whole range must be mapped (Linux answers ENOMEM for
        // a hole, and applying half a change is worse than refusing).  In
        // the lazy world a reservation counts as mapped even though none of
        // its pages exist yet -- the caller checks that via vm_covered and
        // asks us to skip what is not resident.
        if !skip_absent {
            let mut v = start;
            while v < end {
                if self.pte_slot(v).is_none() {
                    return false;
                }
                v += PAGE;
            }
        }
        // Pass 2: rewrite, page by page.
        let mut v = start;
        while v < end {
            if skip_absent && self.pt_absent(v) {
                v = (v | (PT_SPAN - 1)) + 1; // no page table: 2 MiB of nothing
                continue;
            }
            if skip_absent && (self.pte_slot(v).is_none() || self.pte_raw(v).map_or(true, |(_, e)| e & P == 0)) {
                // Not resident (a lazy reservation, or a page in swap): the
                // VMA's permissions already carry the new protection.
                v += PAGE;
                continue;
            }
            let Some(slot) = self.pte_slot(v) else { return false };
            // SAFETY: pte_slot only reports present leaves of this space.
            let mut pte = unsafe { (slot as *const u64).read_volatile() };
            if w && pte & RW == 0 {
                if pte & COW != 0 {
                    // Resolve the copy-on-write first (owner context):
                    // afterwards the entry is RW, COW clear.
                    // SAFETY: owner context, interrupts masked.
                    if !unsafe { self.handle_cow_fault(v) } {
                        return false; // the copy could not be made
                    }
                    // SAFETY: as above.
                    pte = unsafe { (slot as *const u64).read_volatile() };
                } else {
                    // A shared read-only page (code / rodata a fork sibling
                    // or the file cache holds too): copy before handing out
                    // the write.
                    if !self.unshare(v) {
                        return false;
                    }
                    // SAFETY: as above.
                    pte = unsafe { (slot as *const u64).read_volatile() };
                }
            }
            // The plain rewrite: keep the frame, set / clear RW and NX per
            // the asked protection.
            // PROT_NONE keeps the frame (and its data) but drops U/S.
            let mut npte = (pte & PHYS_MASK) | P | (pte & SHARED);
            if !none {
                npte |= US;
            }
            if w {
                npte |= RW;
            }
            if !x {
                npte |= NX;
            }
            if npte != pte {
                // SAFETY: present leaf slot of this space.
                unsafe {
                    (slot as *mut u64).write_volatile(npte);
                    // The TLB may hold the old entry.
                    crate::arch::mmu::flush_page(v);
                }
            }
            v += PAGE;
        }
        true
    }
}

/// Clone one user subtree for `fork` (phase 2.5): every present entry of
/// `src` is duplicated into `dst`, which starts empty.  `level` follows the
/// `free_tree` convention (3 = PDPT, 2 = PD, 1 = PT, whose entries are the
/// process's own pages).  At level 1 the leaf is shared: the refcount table
/// gains an owner and both PTEs (parent's and child's) are rewritten
/// read-only + COW, so whichever side writes first pays for the copy.
///
/// # Safety
/// `src` is a user subtree of a live space, `dst` a fresh, empty table
/// reachable through the direct map; interrupts must be masked.
unsafe fn fork_tree(src: u64, dst: u64, level: u32) -> bool {
    for i in 0..512usize {
        let e = tr_live(src, i);
        if e & P == 0 {
            continue;
        }
        if level == 1 {
            let phys = e & PHYS_MASK;
            if !crate::mem::cow::track(phys) {
                return false; // out of kernel heap: abort, self-heals
            }
            if e & SHARED != 0 {
                // A shared device page: stays shared and writable on both
                // sides; the refcount above keeps the frame alive.
                tw_live(dst, i, e);
            } else if e & RW != 0 {
                // Writable data page: read-only + COW on both sides, the
                // first writer pays for the copy.
                tw_live(src, i, (e & !RW) | COW);
                tw_live(dst, i, (e & !RW) | COW);
            } else {
                // Read-only page (code, rodata): shared as is -- no COW bit,
                // a write stays a protection violation.
                tw_live(dst, i, e);
            }
        } else {
            if e & PS != 0 {
                return false; // user spaces never map huge pages
            }
            let Some(sub) = walk_user(dst, i) else { return false };
            if !fork_tree(e & PHYS_MASK, sub, level - 1) {
                return false;
            }
        }
    }
    true
}

impl Drop for AddressSpace {
    fn drop(&mut self) {
        // A thread group's tables outlive every handle but the last.
        if alloc::rc::Rc::strong_count(&self.refs) > 1 {
            return;
        }
        // SysV shared memory: its attachments end with the last handle.
        crate::user::shm::on_aspace_gone(self.pml4);
        // Never free the tables we are running on.
        if current_cr3() == self.pml4 {
            activate_kernel();
        }
        // SAFETY: the user half is exclusively ours; kernel slots are shared
        // and skipped.
        unsafe {
            for i in 0..256usize {
                if slot_is_kernel(i) {
                    continue;
                }
                let e = tr_live(self.pml4, i);
                if e & P != 0 {
                    free_tree(e & PHYS_MASK, 3);
                }
            }
        }
        crate::mem::pmm::free_page(self.pml4);
    }
}

/// #PF handler: the `crash page` smoke test faults on CRASH_TEST_ADDR and
/// is recovered by mapping a zeroed page; everything else is fatal.
pub fn handle_page_fault(frame: &mut TrapFrame) {
    let cr2 = crate::arch::mmu::fault_addr();
    let err = frame.fault_code();

    if cr2 == CRASH_TEST_ADDR && err & 1 == 0 {
        // The deliberate not-present fault: map a fresh zero page RW+NX and
        // return -- the faulting instruction re-executes and reads zero.
        if let Some(phys) = crate::mem::pmm::alloc_page() {
            if map_4k(cr2 & !(PAGE - 1), phys, RW | NX) {
                crate::kprintln!(
                    "\npage fault #PF at {:#x} (cr2 {:#x}): page mapped, continuing",
                    frame.pc(),
                    cr2
                );
                return;
            }
        }
    }

    // Fatal from here on: the fault may have hit code inside console::_print
    // (PRINT_LOCK held by the interrupted context, which never resumes).
    // Break the lock or the report below would spin forever, silently.
    // SAFETY: this path ends in park(); the interrupted code never runs again.
    unsafe { crate::console::break_print_lock() };

    let why = match () {
        _ if err & 1 == 0 => "not present",
        _ if err & 2 != 0 => "write to read-only",
        _ if err & 4 != 0 => "user access",
        _ if err & 16 != 0 => "instruction fetch",
        _ => "reserved bit",
    };
    crate::kprintln!(
        "\npage fault #PF at {:#x}, cr2 {:#x} ({}), errcode {:#x}",
        frame.pc(),
        cr2,
        why,
        err
    );
    match translate(cr2) {
        Some(p) => crate::kprintln!("cr2 maps to physical {:#x}", p),
        None => crate::kprintln!("cr2 is unmapped"),
    }
    frame.dump_regs();
    crate::arch::irq::park();
}
