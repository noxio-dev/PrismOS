// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Swap (phase 6): a raw partition of a block device used as secondary
// memory.  Reclaim (mem/reclaim.rs) writes anonymous user pages here when
// RAM runs short; the demand-page fault handler (mem/demand.rs) reads them
// back on the next touch.
//
// The device is found at boot by GPT type GUID (the mkimage-built disk
// carries a "PrismOS swap" partition, P4); the space is divided into 4 KiB
// slots of 8 sectors each, handed out from a bitmap.  There is no swap
// format, no bad-slot list, no multiple devices: one partition, one bitmap,
// the simplest thing that makes RAM bigger than RAM.
//
// PTE encoding of a swapped-out page: P = 0 (so any access faults), the
// software bit 9 (the COW slot, free on a not-present entry) set as the
// marker, the slot number in bits 12..59.  The fault handler reconstructs
// the mapping's permissions from the VMA, so none need to be stored.
//
// I/O context: callers run with interrupts masked (syscall or fault path).
// The AHCI driver polls in that situation (mem/blk wait_slots), so a swap
// transfer from a page fault simply works, slowly.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::arch::irq::IrqGuard;
use crate::hw::blk::{read_gpt, BlockDev, GptEntry, Partition, SECTOR};

/// GPT type GUID of the swap partition (uuid5(prismos.noxio.dev, "swap"),
/// little-endian -- what `GptEntry::type_guid` carries).
const SWAP_GUID: [u8; 16] = [
    0xBA, 0x4C, 0xC8, 0x1D, 0x45, 0x59, 0x64, 0x5C, 0xB3, 0xDD, 0x12, 0x29, 0x12, 0xDE, 0x65, 0xD9,
];

/// Software-available PTE bit 9: on a P = 0 entry, "this page lives in swap".
/// (On a present entry the same bit means copy-on-write -- the two meanings
/// never meet: every consumer checks P first.)
pub const SWP: u64 = 1 << 9;
/// Slot bits live in 12..59 (clear of the NX bit at 63 and the marker).
const SLOT_SHIFT: u64 = 12;
const SLOT_MASK: u64 = (1u64 << 47) - 1;

/// Sectors per 4 KiB slot.
const SECT_PER_SLOT: u64 = (4096 / SECTOR) as u64;

struct SwapDev {
    dev: Box<dyn BlockDev>,
    /// Slot count (4 KiB units).
    slots: u64,
    /// Slot bitmap, 1 = used.
    used: Vec<u32>,
}

// Single CPU: swap state is only touched from IRQ-masked contexts, the same
// rule mem/cow.rs documents for its table.
static mut DEV: Option<SwapDev> = None;
static READY: AtomicBool = AtomicBool::new(false);

// Counters (the `meminfo` view of swap health).
static SWAP_IN: AtomicU64 = AtomicU64::new(0);
static SWAP_OUT: AtomicU64 = AtomicU64::new(0);
static IO_ERRORS: AtomicU64 = AtomicU64::new(0);
/// Time spent reading pages back.
static READ_NS: AtomicU64 = AtomicU64::new(0);

/// Scan every disk for a "PrismOS swap" GPT partition and enable it.
/// Called once from the boot sequence, after the disk drivers have probed.
/// The first matching partition wins; more are ignored.  With "/" on a disk,
/// only that disk counts: another one may be another PrismOS's.
pub fn init_autodetect() -> bool {
    let root = crate::fs::fsys::root_disk();
    for i in 0..crate::hw::disk::count() {
        if root.is_some_and(|r| r != i) {
            continue;
        }
        let Some(d) = crate::hw::disk::get(i) else { continue };
        let mut ents = [GptEntry { type_guid: [0; 16], first: 0, last: 0 }; 16];
        let n = read_gpt(&d, &mut ents);
        for e in ents[..n].iter() {
            if e.type_guid == SWAP_GUID && e.last >= e.first {
                let sectors = e.last - e.first + 1;
                let slots = sectors / SECT_PER_SLOT;
                if slots == 0 {
                    continue;
                }
                return enable(i, e.first, slots);
            }
        }
    }
    false
}

/// Enable swap on `slots` 4 KiB slots of disk `disk` starting at LBA `first`.
fn enable(disk: usize, first: u64, slots: u64) -> bool {
    let Some(d) = crate::hw::disk::get(disk) else { return false };
    let words = (slots as usize).div_ceil(32);
    let mut used = Vec::new();
    if used.try_reserve_exact(words).is_err() {
        return false;
    }
    used.resize(words, 0);
    // Slot 0 is never handed out: a PTE of all zeros must never decode as
    // "this page is in swap slot 0" (decode_pte refuses it, and the bitmap
    // agrees).
    if !used.is_empty() {
        used[0] |= 1;
    }
    // SAFETY: boot sequence, interrupts masked, single CPU; the slot is
    // written once and never moved.
    unsafe {
        let slot = core::ptr::addr_of_mut!(DEV);
        slot.write(Some(SwapDev {
            dev: Box::new(Partition { dev: d, start: first, len: slots * SECT_PER_SLOT }),
            slots,
            used,
        }));
    }
    READY.store(true, Ordering::Release);
    crate::kprintln!(
        "swap    : enabled disk{} partition @ LBA {} ({} MiB, {} slots)",
        disk,
        first,
        slots / 256,
        slots
    );
    true
}

pub fn enabled() -> bool {
    READY.load(Ordering::Acquire)
}

fn with_dev<R>(f: impl FnOnce(&mut SwapDev) -> Option<R>) -> Option<R> {
    if !READY.load(Ordering::Acquire) {
        return None;
    }
    let _g = IrqGuard::new();
    // SAFETY: IRQ-masked single-CPU access to our own static.
    unsafe {
        let slot = core::ptr::addr_of_mut!(DEV);
        match &mut *slot {
            Some(d) => f(d),
            None => None,
        }
    }
}

/// Swap PTE for a not-present page in `slot`.
pub fn encode_pte(slot: u32) -> u64 {
    SWP | ((slot as u64) << SLOT_SHIFT)
}

/// The slot a swap PTE points at.
///
/// Bit 9 means "this page lives in swap" **only on a not-present entry**: on
/// a present entry the same bit is the COW marker (vmm.rs), and its physical
/// address would decode as a bogus slot number.  The check lives here, in
/// one place, so no consumer can mistake a COW page for a swap slot -- the
/// shape of the bug that made every fork after the first answer -ENOMEM
/// (the parent's COW pages from the previous fork looked like swap entries,
/// and the bogus slot reads failed the partition bounds check).
pub fn decode_pte(pte: u64) -> Option<u32> {
    if pte & crate::mem::vmm::pte_flags::P != 0 {
        return None; // a present entry: bit 9 is COW, not the swap marker
    }
    if pte & SWP == 0 {
        return None;
    }
    let s = (pte >> SLOT_SHIFT) & SLOT_MASK;
    if s == 0 || s > u32::MAX as u64 {
        return None;
    }
    Some(s as u32)
}

/// Take one free slot.  Slot 0 is never handed out (it would make a PTE of
/// all-zero look like a valid entry -- encode keeps it distinguishable, but
/// a zero PTE must never decode to "in swap").
pub fn slot_alloc() -> Option<u32> {
    with_dev(|d| {
        for (w, bits) in d.used.iter_mut().enumerate() {
            let inv = !*bits;
            if inv == 0 {
                continue;
            }
            let b = inv.trailing_zeros();
            let s = (w as u64 * 32 + b as u64) as u32;
            if s as u64 >= d.slots {
                return None;
            }
            *bits |= 1 << b;
            return Some(s);
        }
        None
    })
}

/// Give a slot back.
pub fn slot_free(slot: u32) {
    let _ = with_dev(|d| {
        let s = slot as u64;
        if s == 0 || s >= d.slots {
            return Some(());
        }
        let (w, b) = ((s / 32) as usize, s % 32);
        d.used[w] &= !(1 << b);
        Some(())
    });
}

pub fn slot_count() -> u64 {
    with_dev(|d| Some(d.slots)).unwrap_or(0)
}

pub fn slots_used() -> u64 {
    with_dev(|d| {
        Some(d.used.iter().map(|w| w.count_ones() as u64).sum())
    })
    .unwrap_or(0)
}

/// Write a resident page (its direct-map alias) out to `slot`.
pub fn write_page(slot: u32, phys: u64) -> bool {
    let Some(va) = crate::mem::vmm::phys_access(phys) else { return false };
    let buf = unsafe { core::slice::from_raw_parts(va as *const u8, 4096) };
    let ok = with_dev(|d| {
        let lba = slot as u64 * SECT_PER_SLOT; // `dev` starts at the partition
        Some(d.dev.write(lba, buf).is_ok())
    })
    .unwrap_or(false);
    if !ok {
        IO_ERRORS.fetch_add(1, Ordering::Relaxed);
    }
    ok
}

/// Read `slot` back into a resident page.
pub fn read_page(slot: u32, phys: u64) -> bool {
    let Some(va) = crate::mem::vmm::phys_access(phys) else { return false };
    let buf = unsafe { core::slice::from_raw_parts_mut(va as *mut u8, 4096) };
    let t0 = crate::arch::clock::now_ns();
    let ok = with_dev(|d| {
        let lba = slot as u64 * SECT_PER_SLOT; // `dev` starts at the partition
        Some(d.dev.read(lba, buf).is_ok())
    })
    .unwrap_or(false);
    READ_NS.fetch_add(crate::arch::clock::now_ns() - t0, Ordering::Relaxed);
    if !ok {
        IO_ERRORS.fetch_add(1, Ordering::Relaxed);
    }
    ok
}

pub fn swap_in_count() -> u64 {
    SWAP_IN.load(Ordering::Relaxed)
}

pub fn swap_out_count() -> u64 {
    SWAP_OUT.load(Ordering::Relaxed)
}

pub fn read_ns() -> u64 {
    READ_NS.load(Ordering::Relaxed)
}

pub fn io_errors() -> u64 {
    IO_ERRORS.load(Ordering::Relaxed)
}

pub fn note_swap_in() {
    SWAP_IN.fetch_add(1, Ordering::Relaxed);
}

pub fn note_swap_out() {
    SWAP_OUT.fetch_add(1, Ordering::Relaxed);
}
