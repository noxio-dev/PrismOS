// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// The file cache behind private file mappings and program images.
//
// `mmap` and `execve` used to read the whole file into fresh frames for every
// process.  Now the pages of a file on disk are read once, kept here, and
// mapped into every process that asks: read-only pages as they are, writable
// private ones copy-on-write, so nobody ever writes into a cached page.
//
//   * The cache is one owner of each of its frames, each mapping another
//     (mem/cow.rs).  A frame the cache drops lives on in its mappings.
//   * Whatever changes a file's bytes calls `invalidate`: the next mapping
//     reads the file again.  Existing mappings keep the old bytes, which
//     MAP_PRIVATE allows.  A new inode is invalidated too: its number may
//     have belonged to a deleted file.
//   * Pages nobody maps are only borrowed RAM: `shrink` gives the least
//     recently used files back when the allocator runs dry (mem/pmm.rs).
//
// The mapping is populated at once, not on faults: a page fault never has to
// reach the file system, and a mapped file may be deleted or its disk
// unmounted.  Only file systems that say so (`FileSystem::cacheable`) are
// cached; the others are read into private frames, as before.
//
// Single CPU, interrupts masked, like the rest of mem/.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::ptr::addr_of_mut;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::irq::IrqGuard;
use crate::fs::vfs::{FileRef, Vfs};
use crate::mem::vmm::{AddressSpace, PAGE};
use crate::mem::{cow, pmm};

/// (mount id, inode).
type Key = (u32, u64);

/// Pages in one block of a file's index.
const BLOCK: u64 = 64;
/// Pages read from the file at a time.
const READ_PAGES: u64 = 32;
/// Bounds on what the index may take of the kernel heap (about 3 MiB).
const MAX_PAGES: u64 = 512 << 8; // 512 MiB
const MAX_FILES: usize = 4096;
/// Pages given back at least, once the cache has to give any.
const SHRINK_BATCH: u64 = 256;

struct Cached {
    /// Frame numbers, 0 = not cached.
    blocks: BTreeMap<u64, Box<[u32; BLOCK as usize]>>,
    /// Last use, in `Cache::clock` ticks.
    used: u64,
}

struct Cache {
    files: BTreeMap<Key, Cached>,
    pages: u64,
    clock: u64,
    /// Counts the invalidations: a read that straddles one is not kept.
    changes: u64,
}

static mut CACHE: Cache = Cache { files: BTreeMap::new(), pages: 0, clock: 0, changes: 0 };
/// The index is being changed: `shrink`, called by an allocation, must wait.
static BUSY: AtomicBool = AtomicBool::new(false);

/// Run `f` on the cache.  `f` must not allocate frames.
fn with<R>(f: impl FnOnce(&mut Cache) -> R) -> R {
    let _g = IrqGuard::new();
    BUSY.store(true, Ordering::Relaxed);
    // SAFETY: interrupts masked, single CPU, and BUSY keeps `shrink` out.
    let r = f(unsafe { &mut *addr_of_mut!(CACHE) });
    BUSY.store(false, Ordering::Relaxed);
    r
}

fn free_pages() -> u64 {
    pmm::stats_snapshot().free_pages.load(Ordering::Relaxed)
}

fn lookup(key: Key, index: u64) -> Option<u64> {
    with(|c| {
        let pfn = c.files.get(&key)?.blocks.get(&(index / BLOCK))?[(index % BLOCK) as usize];
        (pfn != 0).then_some(pfn as u64 * PAGE)
    })
}

/// Pages of `[first, first + n)` that are not cached.
fn missing(key: Key, first: u64, n: u64) -> u64 {
    (first..first + n).filter(|i| lookup(key, *i).is_none()).count() as u64
}

/// The cache drops its hold on a frame.
fn drop_frame(pfn: u32) {
    let phys = pfn as u64 * PAGE;
    if cow::release(phys) {
        pmm::free_page(phys);
    }
}

/// The contents of a file changed: forget its pages.
pub fn invalidate(mount: u32, ino: u64) {
    with(|c| {
        c.changes += 1;
        if let Some(f) = c.files.remove(&(mount, ino)) {
            for pfn in f.blocks.values().flat_map(|b| b.iter()).filter(|p| **p != 0) {
                drop_frame(*pfn);
                c.pages -= 1;
            }
        }
    });
}

/// Forget every file of a mount.
pub fn invalidate_mount(mount: u32) {
    while let Some(ino) = with(|c| c.files.range((mount, 0)..=(mount, u64::MAX)).next().map(|(k, _)| k.1)) {
        invalidate(mount, ino);
    }
}

/// Free about `want` cached pages that nobody maps, oldest files first.
/// Returns how many were freed.
pub fn shrink(want: u64) -> u64 {
    let _g = IrqGuard::new();
    if BUSY.load(Ordering::Relaxed) {
        return 0;
    }
    let want = want.max(SHRINK_BATCH);
    with(|c| {
        let mut order: Vec<(u64, Key)> = Vec::new();
        if order.try_reserve_exact(c.files.len()).is_err() {
            return 0;
        }
        order.extend(c.files.iter().map(|(k, f)| (f.used, *k)));
        order.sort_unstable();
        let mut freed = 0;
        for (_, key) in order {
            if freed >= want {
                break;
            }
            let Some(f) = c.files.get_mut(&key) else { continue };
            f.blocks.retain(|_, b| {
                let mut left = false;
                for pfn in b.iter_mut().filter(|p| **p != 0) {
                    if cow::refcount(*pfn as u64 * PAGE) == 0 {
                        pmm::free_page(*pfn as u64 * PAGE);
                        *pfn = 0;
                        freed += 1;
                    } else {
                        left = true;
                    }
                }
                left
            });
            if f.blocks.is_empty() {
                c.files.remove(&key);
            }
        }
        c.pages -= freed;
        freed
    })
}

/// Cached pages, and those of them nobody maps (what `shrink` can free).
pub fn usage() -> (u64, u64) {
    with(|c| {
        let idle = c
            .files
            .values()
            .flat_map(|f| f.blocks.values())
            .flat_map(|b| b.iter())
            .filter(|p| **p != 0 && cow::refcount(**p as u64 * PAGE) == 0)
            .count();
        (c.pages, idle as u64)
    })
}

/// Room for `n` more pages, without taking the RAM others live on?
fn room(n: u64) -> bool {
    let reserve = (pmm::stats_snapshot().managed_pages / 32).max(512);
    let fits = || {
        let (pages, files) = with(|c| (c.pages, c.files.len()));
        free_pages() >= reserve + n && pages + n <= MAX_PAGES && files < MAX_FILES
    };
    fits() || (shrink(n) > 0 && fits())
}

/// Read pages `[index, index + n)` of `file` into the cache.  Failing to is
/// not an error: `pin` then finds nothing.
fn fill(vfs: &mut Vfs, file: &FileRef, index: u64, n: u64, buf: &mut [u8]) {
    let key = file.key();
    if !room(n) {
        return;
    }
    let changes = with(|c| c.changes);
    let buf = &mut buf[..(n * PAGE) as usize];
    let Some(got) = read_full(vfs, file, index * PAGE, buf) else { return };
    buf[got..].fill(0);
    for i in 0..(got as u64).div_ceil(PAGE) {
        let Some(phys) = pmm::alloc_page() else { return };
        if !cow::prepare(phys) {
            pmm::free_page(phys);
            return;
        }
        let src = &buf[(i * PAGE) as usize..][..PAGE as usize];
        let Some(dst) = crate::mem::vmm::phys_access(phys) else {
            pmm::free_page(phys);
            return;
        };
        // SAFETY: the kernel alias of a whole page that is ours alone.
        unsafe { core::ptr::copy_nonoverlapping(src.as_ptr(), dst as *mut u8, PAGE as usize) };
        let kept = with(|c| {
            if c.changes != changes {
                return false; // written to while we were reading
            }
            c.clock += 1;
            let used = c.clock;
            let f = c.files.entry(key).or_insert_with(|| Cached { blocks: BTreeMap::new(), used });
            f.used = used;
            let at = index + i;
            let b = f.blocks.entry(at / BLOCK).or_insert_with(|| Box::new([0; BLOCK as usize]));
            let e = &mut b[(at % BLOCK) as usize];
            if *e != 0 {
                return false; // someone else read it meanwhile
            }
            *e = (phys / PAGE) as u32;
            c.pages += 1;
            true
        });
        if !kept {
            pmm::free_page(phys);
        }
    }
}

/// Fill `buf` from `file`; short only at the end of the file.
fn read_full(vfs: &mut Vfs, file: &FileRef, off: u64, buf: &mut [u8]) -> Option<usize> {
    let mut done = 0;
    while done < buf.len() {
        match vfs.read_ref(file, off + done as u64, &mut buf[done..]) {
            Ok(0) => break,
            Ok(n) => done += n,
            Err(_) => return None,
        }
    }
    Some(done)
}

/// The cached frame of page `index`, with one more owner: the caller.
/// `end`: how far the caller is going to read, in pages.
fn pin(vfs: &mut Vfs, file: &FileRef, index: u64, end: u64, buf: &mut [u8]) -> Option<u64> {
    let key = file.key();
    let phys = match lookup(key, index) {
        Some(p) => p,
        None => {
            let mut n = 1;
            while n < READ_PAGES && index + n < end && lookup(key, index + n).is_none() {
                n += 1;
            }
            fill(vfs, file, index, n, buf);
            lookup(key, index)?
        }
    };
    // `prepare` ran when the page came in: this neither fails nor allocates.
    cow::track(phys).then_some(phys)
}

/// Map `len` bytes of `file` from `off` at `va`, private to `a` (both page
/// aligned, the range free, and inside the file's last page).  False = out of
/// memory or a read error, with part of the range mapped: the caller unmaps.
pub fn map_private(a: &mut AddressSpace, vfs: &mut Vfs, file: &FileRef, off: u64, va: u64, len: u64, w: bool, x: bool) -> bool {
    let (first, n) = (off / PAGE, len / PAGE);
    let cached = vfs.cacheable(file);
    let need = if cached { missing(file.key(), first, n) } else { n };
    // Asking for more than there is must not cost other programs their life.
    if need > free_pages() && need > free_pages() + usage().1 + crate::mem::swap::slot_count() as u64 {
        return false;
    }
    if !crate::mem::reclaim::ensure_free(need) {
        return false;
    }
    if cached {
        with(|c| {
            c.clock += 1;
            if let Some(f) = c.files.get_mut(&file.key()) {
                f.used = c.clock;
            }
        });
    }
    let mut buf: Vec<u8> = Vec::new();
    let room = (n.min(READ_PAGES) * PAGE) as usize;
    if buf.try_reserve_exact(room).is_err() {
        return false;
    }
    buf.resize(room, 0);
    let mut i = 0;
    while i < n {
        let at = va + i * PAGE;
        if cached {
            if let Some(phys) = pin(vfs, file, first + i, first + n, &mut buf) {
                if !a.map_page_private(at, phys, w, x) {
                    if cow::release(phys) {
                        pmm::free_page(phys);
                    }
                    return false;
                }
                i += 1;
                continue;
            }
        }
        // Not a file to cache, or no room to: frames of the caller's own.
        let run = if cached { 1 } else { (n - i).min(READ_PAGES) };
        let part = &mut buf[..(run * PAGE) as usize];
        if !a.alloc_map(at, run * PAGE, w, x) {
            return false;
        }
        let Some(got) = read_full(vfs, file, (first + i) * PAGE, part) else { return false };
        if !a.write(at, &part[..got], true) {
            return false;
        }
        i += run;
    }
    true
}
