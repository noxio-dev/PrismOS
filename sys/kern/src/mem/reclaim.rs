// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Memory reclaim + the OOM killer (phase 6).
//
// Reclaim is the second half of demand paging: a page can only be handed
// out twice if something took it away in between.  The sweeper walks every
// live group leader's anonymous regions (the VMAs of mem/vma.rs) and evicts
// resident pages to swap (mem/swap.rs) with a clock-style second chance on
// the PTE accessed bit:
//
//   accessed set  ->  clear the bit, spare the page this sweep;
//   accessed clear ->  the page was not touched since the previous sweep:
//                      write it to a swap slot, turn its PTE into a swap
//                      entry (P = 0, marker, slot number), free the frame.
//
// Never evicted: COW pages (their frame belongs to several spaces), shared
// device pages, `mlock`ed regions, anything a VMA does not vouch for (the
// program image, filled file mappings, the kernel).
//
// `alloc_frame` is the PMM wrapper the demand-path uses: try the PMM, sweep
// under pressure, and if nothing can be reclaimed at all, kill a process
// instead of panicking -- the OOM killer picks the group leader with the
// most resident pages (never the current process, which is about to get a
// clean SIGSEGV / -ENOMEM answer instead) and lets the allocation retry.
//
// All of this runs with interrupts masked (syscall or fault context, single
// CPU): no locks, one recursion guard.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::arch::irq::IrqGuard;
use crate::mem::swap;
use crate::mem::vma::VmaKind;
use crate::mem::vmm::{self, AddressSpace};

// PTE bits this module reads and writes (vmm.rs owns the truth).
const P: u64 = vmm::pte_flags::P;
const A: u64 = vmm::pte_flags::A;
const COW: u64 = vmm::pte_flags::COW;
const SHARED: u64 = vmm::pte_flags::SHARED;
const PHYS_MASK: u64 = vmm::pte_flags::PHYS_MASK;

/// Reentrancy guard: the sweeper itself allocates nothing, but the swap
/// driver paths could reach back into the allocator on a bad day.
static IN_SWEEP: AtomicBool = AtomicBool::new(false);
static IN_OOM: AtomicBool = AtomicBool::new(false);

// Counters for meminfo.
static SWEEPS: AtomicU64 = AtomicU64::new(0);
static SCANNED: AtomicU64 = AtomicU64::new(0);
static EVICTED: AtomicU64 = AtomicU64::new(0);
static OOM_KILLS: AtomicU64 = AtomicU64::new(0);

/// Pages to evict at most per sweep (also the batch one leader may lose).
const SWEEP_BATCH: usize = 128;

/// One resident anonymous page -> swap.  True when the page left RAM.
///
/// # Safety
/// IRQ-masked sweep context; rewrites PTEs of `a` (possibly the live space,
/// which `set_pte_raw` handles).
unsafe fn evict_one(a: &AddressSpace, va: u64, pte: u64, slot_addr: u64) -> bool {
    if pte & P == 0 {
        return false; // already not-present (a swap entry): nothing to do
    }
    if pte & (COW | SHARED) != 0 {
        return false; // shared with a fork sibling / a device: not ours alone
    }
    if crate::mem::cow::refcount(pte & PHYS_MASK) > 1 {
        return false; // a read-only page a fork sibling maps too
    }
    // A VMA must vouch for the page: anonymous, unlocked.
    let Some(v) = a.vm_find(va) else { return false };
    if v.kind != VmaKind::Anon || v.locked {
        return false;
    }
    if !swap::enabled() {
        return false; // nowhere to put it: keep it resident
    }
    // Second chance: a page touched since the previous sweep gets to stay;
    // its accessed bit is cleared so the next sweep can judge it fairly.
    if pte & A != 0 {
        // SAFETY: sweep context, see the safety contract above.
        unsafe { a.set_pte_raw(va, slot_addr, pte & !A) };
        return false;
    }
    let Some(slot) = swap::slot_alloc() else { return false };
    let phys = pte & PHYS_MASK;
    if !swap::write_page(slot, phys) {
        swap::slot_free(slot);
        return false;
    }
    // The page is on disk: turn the entry into a swap PTE and give the
    // frame back.  invlpg only matters when the victim is the live space.
    // SAFETY: sweep context, see the safety contract above.
    unsafe { a.set_pte_raw(va, slot_addr, swap::encode_pte(slot)) };
    crate::mem::pmm::free_page(phys);
    swap::note_swap_out();
    true
}

/// Sweep every leader's anonymous pages, evicting at most `max_evict`.
/// Returns the number of pages freed.
pub fn sweep(max_evict: usize) -> usize {
    if !swap::enabled() || IN_SWEEP.swap(true, Ordering::Acquire) {
        return 0;
    }
    let _g = IrqGuard::new();
    let mut total = 0usize;
    SCANNED.fetch_add(crate::user::process::count_leaders() as u64, Ordering::Relaxed);
    crate::user::process::reclaim_for_each_leader(|p| {
        if total >= max_evict {
            return;
        }
        let Some(a) = p.aspace.as_ref() else { return };
        let mut evicted = 0usize;
        // SAFETY: IRQ-masked sweep context; `set_pte_raw` only rewrites
        // leaves of this space (it handles the invlpg itself).
        a.scan_user_leaves(|va, pte, slot_addr| {
            if unsafe { evict_one(a, va, pte, slot_addr) } {
                evicted += 1;
            }
            evicted + total < max_evict
        });
        // Charge the owner: its resident set shrank by what left for swap.
        p.rss_pages = p.rss_pages.saturating_sub(evicted as u64);
        p.swap_pages += evicted as u64;
        total += evicted;
    });
    IN_SWEEP.store(false, Ordering::Release);
    if total > 0 {
        SWEEPS.fetch_add(1, Ordering::Relaxed);
        EVICTED.fetch_add(total as u64, Ordering::Relaxed);
    }
    total
}

/// `sweep` until something leaves, or nothing can: a first pass may only
/// clear accessed bits, the next then finds the pages idle since.
pub fn sweep_hard(max_evict: usize) -> usize {
    (0..3).map(|_| sweep(max_evict)).find(|n| *n > 0).unwrap_or(0)
}

/// Is the machine only moving pages?  When the programs that run need more
/// RAM than there is, each takes from the other what it is about to touch,
/// and nothing advances although every allocation succeeds.  True once a
/// window of `THRASH_NS` went mostly into reading swap back.
fn thrashing() -> bool {
    const THRASH_NS: u64 = 4_000_000_000;
    static SINCE: AtomicU64 = AtomicU64::new(0);
    static READ_THEN: AtomicU64 = AtomicU64::new(0);
    let (now, read) = (crate::arch::clock::now_ns(), swap::read_ns());
    let elapsed = now - SINCE.load(Ordering::Relaxed);
    if elapsed < THRASH_NS {
        return false;
    }
    let busy = read - READ_THEN.load(Ordering::Relaxed);
    SINCE.store(now, Ordering::Relaxed);
    READ_THEN.store(read, Ordering::Relaxed);
    // A window that spans a quiet time says nothing: its share is low.
    busy > elapsed / 2
}

/// One physical frame, reclaiming or killing for it if RAM is out.
/// The frame is zeroed (the PMM zeroes everything it hands out).
pub fn alloc_frame() -> Option<u64> {
    if let Some(p) = crate::mem::pmm::alloc_page() {
        return Some(p);
    }
    // Out of RAM: reclaim what has not been touched lately.
    if swap::enabled() {
        if thrashing() {
            oom_try_kill();
        }
        sweep_hard(SWEEP_BATCH);
        if let Some(p) = crate::mem::pmm::alloc_page() {
            return Some(p);
        }
    }
    // Nothing to reclaim (or no swap): end a process rather than the kernel.
    if oom_try_kill() {
        if let Some(p) = crate::mem::pmm::alloc_page() {
            return Some(p);
        }
    }
    None
}

/// Best effort "there is room for `pages` more": sweep (and, as a last
/// resort, kill) until the PMM margin is back.  False = even that failed;
/// the caller answers -ENOMEM.
pub fn ensure_free(pages: u64) -> bool {
    loop {
        let free = crate::mem::pmm::stats_snapshot().free_pages.load(Ordering::Relaxed);
        if free >= pages + 256 + pages / 512 {
            return true;
        }
        // File pages nobody maps cost nothing to give back.
        if crate::mem::filemap::shrink(pages + 256 + pages / 512 - free) > 0 {
            continue;
        }
        let mut freed = 0usize;
        if swap::enabled() {
            freed = sweep_hard(SWEEP_BATCH);
        }
        if freed == 0 && !oom_try_kill() {
            // Nothing more can move: grant the request only if it fits raw.
            return free >= pages;
        }
    }
}

/// The OOM killer: terminate the process with the largest resident set
/// (the whole thread group goes with it) so the kernel keeps running.
/// Never the current process -- its own allocation already has a clean
/// failure path (-ENOMEM / SIGSEGV, like every syscall answer).
pub fn oom_try_kill() -> bool {
    if IN_OOM.swap(true, Ordering::Acquire) {
        return false;
    }
    let _g = IrqGuard::new();
    let cur_tgid = crate::user::process::current().map_or(0, |p| p.tgid);
    let victim = crate::user::process::oom_victim(cur_tgid);
    let ok = match victim {
        Some((pid, rss)) => {
            crate::kprintln!(
                "\noom     : out of physical memory -- killing pid {} ({} kB resident)",
                pid,
                rss * 4
            );
            crate::user::process::kill(pid)
        }
        None => false,
    };
    IN_OOM.store(false, Ordering::Release);
    if ok {
        OOM_KILLS.fetch_add(1, Ordering::Relaxed);
    }
    ok
}

pub fn sweeps() -> u64 {
    SWEEPS.load(Ordering::Relaxed)
}

pub fn pages_evicted() -> u64 {
    EVICTED.load(Ordering::Relaxed)
}

pub fn oom_kills() -> u64 {
    OOM_KILLS.load(Ordering::Relaxed)
}
