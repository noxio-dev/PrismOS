// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Shared physical pages (phase 2.5): the owner counts behind copy-on-write.
//
// The PMM is a bitmap: it knows only "used / free", not how many owners a
// page has.  `fork` maps the parent's pages into the child, the file cache
// (mem/filemap.rs) maps its pages into every process that maps the file, and
// a GEM or tmpfs object keeps its frames while they are mapped.  This module
// counts the owners of those pages:
//
//   * a count of 0 means "one owner, nothing recorded", the common case;
//     `track` adds an owner (0 -> 2 -> 3 ...);
//   * `release` drops one owner and says whether the caller was the last
//     one, who must then hand the page back to the PMM;
//   * `refcount` is what the #PF handler consults: 0 = "already exclusively
//     mine" (just make it writable again), otherwise "copy before writing".
//
// One u32 per frame, in pages allocated for each 4 MiB of physical memory the
// first time a frame there is shared, and kept.  A lookup is two reads,
// and sharing hundreds of MiB asks nothing of the kernel heap but the
// table of those pages (8 bytes per 4 MiB).
//
// Single CPU: every mutation runs with interrupts masked (the paths that
// reach us are already; the IrqGuard is for a stray caller).

use alloc::vec::Vec;
use core::ptr::addr_of_mut;

use crate::arch::irq::IrqGuard;

const PAGE: u64 = 4096;
/// Counts in one page.
const PER_LEAF: u64 = PAGE / 4;

/// Kernel address of the counts of each `PER_LEAF` frames, 0 = none shared yet.
static mut LEAVES: Vec<u64> = Vec::new();
static mut SHARED_PAGES: usize = 0;

/// Where the count of `phys` lives, if its leaf exists.
fn slot(phys: u64) -> Option<*mut u32> {
    let pfn = phys / PAGE;
    // SAFETY: interrupts masked (callers); the leaf is a whole page of ours.
    unsafe {
        let leaves = &*addr_of_mut!(LEAVES);
        let leaf = leaves.get((pfn / PER_LEAF) as usize).copied()?;
        (leaf != 0).then(|| (leaf as *mut u32).add((pfn % PER_LEAF) as usize))
    }
}

/// Make sure a later `track(phys)` cannot fail nor allocate.
pub fn prepare(phys: u64) -> bool {
    let _g = IrqGuard::new();
    if slot(phys).is_some() {
        return true;
    }
    let i = (phys / PAGE / PER_LEAF) as usize;
    // Before touching the table: the allocator may call the file cache for
    // memory, which reads counts.
    let Some(page) = crate::mem::pmm::alloc_page() else { return false };
    let leaf = crate::mem::vmm::phys_access(page).unwrap_or_else(|| crate::mem::vmm::phys_to_virt(page));
    // SAFETY: interrupts masked, no reference to the table is alive.
    let t = unsafe { &mut *addr_of_mut!(LEAVES) };
    if i >= t.len() {
        if t.try_reserve(i + 1 - t.len()).is_err() {
            crate::mem::pmm::free_page(page);
            return false;
        }
        t.resize(i + 1, 0);
    }
    t[i] = leaf;
    true
}

/// One more owner for `phys`.  Returns false when its count cannot be
/// recorded -- the caller must then not share the page (an untracked shared
/// page would be freed by both owners later).
pub fn track(phys: u64) -> bool {
    let _g = IrqGuard::new();
    if !prepare(phys) {
        return false;
    }
    let Some(p) = slot(phys) else { return false };
    // SAFETY: a count of ours, interrupts masked.
    unsafe {
        match p.read() {
            0 => {
                p.write(2);
                *addr_of_mut!(SHARED_PAGES) += 1;
            }
            n => p.write(n.saturating_add(1)),
        }
    }
    true
}

/// How many owners `phys` has (0 = single owner, untracked).
pub fn refcount(phys: u64) -> u32 {
    let _g = IrqGuard::new();
    // SAFETY: a count of ours.
    slot(phys).map_or(0, |p| unsafe { p.read() })
}

/// One owner lets go of `phys`.  Returns true when it was the last one and
/// must hand the page back to the PMM itself; false when others remain.
pub fn release(phys: u64) -> bool {
    let _g = IrqGuard::new();
    let Some(p) = slot(phys) else { return true };
    // SAFETY: a count of ours, interrupts masked.
    unsafe {
        match p.read() {
            0 => true,
            // One owner remains: nothing to record any more.
            1 | 2 => {
                p.write(0);
                *addr_of_mut!(SHARED_PAGES) -= 1;
                false
            }
            n => {
                p.write(n - 1);
                false
            }
        }
    }
}

/// Pages with several owners, for `meminfo` diagnostics.
pub fn shared_pages() -> usize {
    // SAFETY: scalar read.
    unsafe { *addr_of_mut!(SHARED_PAGES) }
}
