// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Memory management: physical page allocator (bitmap), virtual memory
// (own page tables, direct map, W^X), the kernel heap (buddy + slab) and
// the shared-page refcounts behind copy-on-write (phase 2.5).

// Phase 6 (this working tree): demand paging, lazy allocation, reclaim,
// swap and the OOM killer, on top of the pieces above.
pub mod cow;
pub mod demand;
pub mod filemap;
pub mod heap;
pub mod pmm;
pub mod reclaim;
pub mod swap;
pub mod vma;
pub mod vmm;
