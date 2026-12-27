// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// VMA lists (phase 6): the kernel-side bookkeeping of the *lazy* user
// regions -- anonymous memory (the `brk` heap, `mmap(MAP_ANONYMOUS)`, the
// user stack, `PROT_NONE` reservations).  Before this, the page tables were
// the only record of what was mapped, and every anonymous page was backed by
// a physical frame the moment the mapping existed.  With the list:
//
//   * `mmap` / `brk` growth only *reserve* virtual space (a VMA, no PTEs,
//     no frames): the RAM is consumed on the first touch, through the
//     demand-page fault handler (mem/demand.rs) -- demand paging and lazy
//     allocation;
//   * `mprotect` can re-protect pages that are not resident yet (the VMA
//     carries the protection the fault handler will apply);
//   * `mmap` placement and `munmap` know about ranges whose PTEs are absent,
//     so two lazy reservations can never collide;
//   * reclaim (mem/reclaim.rs) only ever evicts pages a VMA vouches for --
//     a swapped-out page is faulted back with the VMA's permissions.
//
// Regions that are fully resident by construction (the program image, the
// filled file mappings, the signal trampoline, DRM / tmpfs shared frames)
// need no VMA: their PTEs speak for themselves.  The stack is the one eager
// region that still gets a VMA -- reclaim may evict its pages, and the
// fault handler needs the VMA to swap them back in.
//
// The list lives behind an `Rc<RefCell<..>>` owned by the `AddressSpace`
// (vmm.rs): threads (CLONE_VM) share it, `fork` gives the child a copy.
// Single CPU, no SMP: every mutation runs with interrupts masked (syscall
// context or the interrupt-gate fault path), the same discipline as
// mem/cow.rs -- the RefCell adds trap safety, not concurrency.

use alloc::vec::Vec;

/// What backs a region.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum VmaKind {
    /// A `PROT_NONE` reservation (the loader idiom): no PTEs, no frames,
    /// any access SIGSEGVs until `mprotect` turns the region into `Anon`.
    None,
    /// Anonymous memory: absent pages demand-fill as zero pages with the
    /// VMA's permissions; resident pages are reclaim candidates.
    Anon,
    /// The pages of a file mapping that lie wholly past end of file: never
    /// backed, any access raises SIGBUS.
    Bus,
}

/// One reserved region: `[start, end)`, page-aligned, exclusive end.
#[derive(Clone, Copy, Debug)]
pub struct Vma {
    pub start: u64,
    pub end: u64,
    /// Writable (the RW bit the fault handler maps absent pages with).
    pub w: bool,
    /// Executable (absence of NX).
    pub x: bool,
    /// `mlock`ed: reclaim never evicts pages of this region.
    pub locked: bool,
    pub kind: VmaKind,
}

impl Vma {
    fn covers(&self, addr: u64) -> bool {
        addr >= self.start && addr < self.end
    }

    fn overlaps(&self, start: u64, end: u64) -> bool {
        self.start < end && start < self.end
    }
}

/// The per-address-space list, kept sorted by start.
#[derive(Clone, Default)]
pub struct VmaList {
    vmas: Vec<Vma>,
}

impl VmaList {
    pub fn new() -> VmaList {
        VmaList { vmas: Vec::new() }
    }

    /// The indices of the regions that overlap `[start, end)`.  They are
    /// disjoint and sorted: two binary searches (a compiler holds thousands
    /// of them, and maps or unmaps some all the time).
    fn span(&self, start: u64, end: u64) -> core::ops::Range<usize> {
        if start >= end {
            return 0..0;
        }
        let first = self.vmas.partition_point(|v| v.end <= start);
        let last = self.vmas.partition_point(|v| v.start < end);
        first..last.max(first)
    }

    /// The region covering `addr`, if any.
    pub fn find(&self, addr: u64) -> Option<Vma> {
        let i = self.vmas.partition_point(|v| v.end <= addr);
        self.vmas.get(i).copied().filter(|v| v.covers(addr))
    }

    /// Does `[start, start + len)` overlap any reservation?  (Placement.)
    pub fn overlaps(&self, start: u64, len: u64) -> bool {
        let Some(end) = start.checked_add(len) else { return true };
        !self.span(start, end).is_empty()
    }

    /// End of the last reservation that overlaps `[start, end)`.
    pub fn last_overlap(&self, start: u64, end: u64) -> Option<u64> {
        self.vmas[self.span(start, end)].last().map(|v| v.end)
    }

    /// Is every page of `[start, end)` covered by a reservation?
    /// (`mprotect` / `mlock` range check for not-yet-resident regions.)
    pub fn covered(&self, start: u64, end: u64) -> bool {
        let mut v = start;
        while v < end {
            match self.find(v) {
                Some(reg) => v = reg.end.max(v + 4096),
                None => return false,
            }
        }
        true
    }

    /// Remove the reservations covering `[start, end)` (munmap / MAP_FIXED /
    /// a shrinking brk), cutting the edge regions in half where needed.
    pub fn remove_range(&mut self, start: u64, end: u64) {
        let span = self.span(start, end);
        let Some((first, last)) = self.vmas[span.clone()].first().copied().zip(self.vmas[span.clone()].last().copied())
        else {
            return;
        };
        let left = (first.start < start).then_some(Vma { end: start, ..first });
        let right = (end < last.end).then_some(Vma { start: end, ..last });
        self.vmas.splice(span, left.into_iter().chain(right));
    }

    /// Record a new reservation (the caller has already chosen a free range).
    pub fn insert(&mut self, v: Vma) {
        self.remove_range(v.start, v.end);
        let at = self.vmas.partition_point(|o| o.start < v.start);
        self.vmas.insert(at, v);
    }

    /// Re-protect the reserved parts of `[start, end)`, splitting the
    /// regions at the edges so that a guard page inside a large reservation
    /// changes that page only.  `none` = PROT_NONE.  A `Bus` region keeps its
    /// kind.  Holes are left alone (the caller checks coverage).
    pub fn set_prot(&mut self, start: u64, end: u64, w: bool, x: bool, none: bool) {
        let mut out = Vec::with_capacity(self.vmas.len() + 2);
        for v in self.vmas.drain(..) {
            if !v.overlaps(start, end) {
                out.push(v);
                continue;
            }
            if v.start < start {
                out.push(Vma { end: start, ..v });
            }
            let mut mid = Vma { start: v.start.max(start), end: v.end.min(end), w, x, ..v };
            if mid.kind != VmaKind::Bus {
                mid.kind = if none { VmaKind::None } else { VmaKind::Anon };
            }
            out.push(mid);
            if end < v.end {
                out.push(Vma { start: end, ..v });
            }
        }
        self.vmas = out;
    }

    /// `mlock` / `munlock`: mark the covered regions reclaim-immune.
    pub fn set_locked(&mut self, start: u64, end: u64, locked: bool) {
        for v in self.vmas.iter_mut() {
            if v.overlaps(start, end) {
                v.locked = locked;
            }
        }
    }

    /// Reserved (virtual) anonymous pages: what `VmSize` reports for the
    /// lazy regions.
    pub fn reserved_pages(&self) -> u64 {
        self.vmas.iter().map(|v| (v.end - v.start) / 4096).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.vmas.is_empty()
    }

    /// The reservations, in start order.
    pub fn iter(&self) -> impl Iterator<Item = &Vma> {
        self.vmas.iter()
    }
}
