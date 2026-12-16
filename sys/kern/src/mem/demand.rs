// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Demand paging (phase 6): the service behind every not-present fault in
// ring 3.  Before this, a ring-3 fault meant the process died -- the only
// recovered case was a copy-on-write page (fork, mem/cow.rs via vmm.rs).
// Now the fault path is, in order:
//
//   1. write on a COW page        -> copied or re-armed (vmm.rs, unchanged)
//   2. a VMA vouches for the page -> demand service:
//        a swap entry in the PTE  -> read the page back (mem/swap.rs)
//        an anonymous region      -> a fresh zeroed frame (lazy allocation:
//                                    the RAM is consumed here, at the first
//                                    touch, not when the mapping was made)
//   3. nothing vouches for it     -> the process dies, as before (SIGSEGV).
//
// Called from arch/intr.rs with the faulting process's CR3 live and
// interrupts masked (interrupt gate).  Kernel-mode faults (the `crash page`
// smoke test) never reach here -- vmm::handle_page_fault keeps them.
//
// Borrowing shape: the fault path holds the running process as a single
// `&'static mut Process` and immediately splits it into its fields (the
// address space and the accounting counters), so the fill helpers can map
// (`&mut AddressSpace`) and charge (`&mut u64`) without overlapping
// borrows -- the same field-splitting the rest of process.rs relies on.

use crate::mem::reclaim;
use crate::mem::swap;
use crate::mem::vma::{Vma, VmaKind};
use crate::mem::vmm::{self, AddressSpace, PAGE};
use crate::user::process;
use crate::user::process::Process;

/// Service a ring-3 #PF at `cr2` (errcode = the exception's error code).
/// True = resolved, the faulting instruction re-executes.
pub fn handle_user_fault(cr2: u64, errcode: u64) -> bool {
    let Some(cur) = process::current() else { return false };
    if cr2 < vmm::USER_BASE || cr2 >= vmm::USER_END {
        return false;
    }
    let Process { aspace, rss_pages, swap_pages, fault_min, fault_maj, .. } = cur;
    let Some(a) = aspace.as_mut() else { return false };
    // The permission check needs the VMA even on the swap-in path.
    let Some(v) = a.vm_find(cr2) else { return false };
    if v.kind == VmaKind::None {
        return false; // a PROT_NONE reservation: touching it is the program's bug
    }
    if errcode & 0x2 != 0 && !v.w {
        return false; // write outside the mapping's rights
    }
    if errcode & 0x10 != 0 && !v.x {
        return false; // instruction fetch outside the mapping's rights
    }
    if errcode & 0x1 != 0 {
        // A present page (the COW case already ran in intr.rs): a genuine
        // protection violation, not a demand fault.
        return false;
    }

    let page = cr2 & !(PAGE - 1);
    match a.pte_raw(page) {
        // Leaf exists: swap entry -> read back; present -> not ours; zero ->
        // an anonymous page touched for the first time.
        Some((_, pte)) => {
            if pte & vmm::pte_flags::P != 0 {
                return false;
            }
            match swap::decode_pte(pte) {
                Some(slot) => swap_in(a, page, slot, &v, rss_pages, swap_pages, fault_maj),
                None => demand_fill(a, page, &v, rss_pages, fault_min),
            }
        }
        // The leaf table itself is missing: same as a zero entry.
        None => demand_fill(a, page, &v, rss_pages, fault_min),
    }
}

/// First touch of an anonymous page: a fresh zeroed frame, mapped with the
/// VMA's permissions.  The frame comes from `reclaim::alloc_frame`, which
/// sweeps swap candidates and, as the last resort, kills a process.
fn demand_fill(
    a: &mut AddressSpace,
    page: u64,
    v: &Vma,
    rss: &mut u64,
    fault_min: &mut u64,
) -> bool {
    let Some(phys) = reclaim::alloc_frame() else { return false };
    if !a.map_page(page, phys, v.w, v.x) {
        // The table walk could not get its page-table pages: give the frame
        // back and report; the process dies through the regular path.
        crate::mem::pmm::free_page(phys);
        return false;
    }
    *rss += 1;
    *fault_min += 1;
    true
}

/// The page lives in swap: read it back, remap it, free the slot.
fn swap_in(
    a: &mut AddressSpace,
    page: u64,
    slot: u32,
    v: &Vma,
    rss: &mut u64,
    swapped: &mut u64,
    fault_maj: &mut u64,
) -> bool {
    let Some(phys) = reclaim::alloc_frame() else { return false };
    if !swap::read_page(slot, phys) {
        // I/O failure: keep the slot (the data is still on disk), the
        // process dies with the fault -- same containment as any other
        // kernel-side I/O loss, no panic.
        crate::mem::pmm::free_page(phys);
        return false;
    }
    if !a.map_page(page, phys, v.w, v.x) {
        crate::mem::pmm::free_page(phys);
        return false;
    }
    swap::slot_free(slot);
    *rss += 1;
    *swapped = swapped.saturating_sub(1);
    *fault_maj += 1;
    swap::note_swap_in();
    true
}
