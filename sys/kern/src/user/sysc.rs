// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// The memory / process half of the newlib syscall set (phase 3.1); the
// file-descriptor half lives in user/fd.rs.  What is here:
//
//   21 brk(addr)                      the program break: sbrk's engine
//   22 mmap(addr,len,prot,flags,fd,off) anonymous and private file
//                                      mappings, first-fit above
//                                      USER_MMAP_BASE (vmm.rs)
//   23 munmap(addr, len)              give pages back
//   24 chdir(path)                    the per-process cwd (process.rs)
//   25 getcwd(buf, size)              ... and read it back
//   35 uname(buf)                     struct utsname, the classic six
//
// Phase 3.2 (the mlibc prerequisites, first step):
//
//   36 arch_prctl(code, addr)         the FS/GS base pair TLS lives on
//   40 mprotect(addr, len, prot)      re-protect mapped pages (COW-aware)
//   43 clock_gettime(clk, ts)         the nanosecond clock / RTC time (3.5.1)
//
// (The futex, sigaction / sigprocmask, poll / select halves of the phase
// live in user/futex.rs, user/signal.rs and user/fd.rs.)
//
// Design notes.
//
// * `brk` keeps the Unix of 1975 contract: one break per process, growing
//   up from the end of the loaded image, page-granular underneath
//   (byte-granular in the value), `-` nothing on failure -- Linux answers
//   the *old* break and so do we.  The heap lives between the image and
//   USER_MMAP_BASE; newlib's `sbrk` (phase 3.2) is a thin wrapper around
//   it.  A fork child inherits the break with the copy-on-write pages.
//   Phase 6 made growth lazy: the new span is a VMA reservation, the RAM
//   arrives page by page on the first touch (mem/demand.rs).
// * `mmap` supports MAP_ANONYMOUS (zero pages, MAP_SHARED included: it is
//   just memory) and MAP_PRIVATE file mappings (filled eagerly through
//   the VFS `pread` -- the description's offset is never touched; bytes
//   past EOF read as zero instead of the POSIX SIGBUS).  W^X is enforced
//   like everywhere (PROT_WRITE | PROT_EXEC: private anonymous only).  Phase 6: private
//   anonymous mappings are lazy -- a VMA reservation only (mem/vma.rs), no
//   PTEs, no frames; the demand-page fault handler fills them in on the
//   first touch, and reclaim may evict them to swap.  PROT_NONE stays the
//   loader's reservation idiom (now with kind None: no PTEs at all, any
//   access SIGSEGVs; mprotect turns the reservation anonymous) and is
//   refused for files: a page nobody may touch has nothing to be filled with.
//   Without MAP_FIXED the address is a hint we ignore: the first fit
//   above USER_MMAP_BASE wins.  MAP_SHARED file mappings (phase 2.2 for
//   Xorg) map the file's own RAM frames, so they work on tmpfs only
//   (/dev/shm, /tmp, memfd); a *read-only* MAP_SHARED of a file on another
//   file system (ext4 ...) has no write coherence to share and falls back
//   to the eager private file mapping path -- see `mmap_shared_file`.
//   Free ranges are found by probing the page tables (`range_free`) *and*
//   the VMA list (`vm_overlaps`) -- since phase 6 the two records together
//   say what is taken: resident pages in the PTEs, lazy reservations in
//   the VMAs.  munmap unmasks whatever is there (absent pages and swap
//   entries included), like on Linux.
// * `chdir` / `getcwd`: the cwd is a plain String in the PCB (fork copies
//   it, execve keeps it; the shell's own cwd is a different one in
//   fsys.rs).  `getcwd` returns the length including the NUL, -ERANGE
//   when the buffer cannot hold it -- the contract newlib's getcwd
//   wrapper expects.
// * `uname` fills the 6 x 65-byte utsname from lib/uts.rs: "PrismOS", the
//   node name, the crate version, "#<build> <date>" (build.rs), "x86_64",
//   "(none)".

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::fs::vfs::{FileType, O_READ, O_WRITE};
use crate::mem::vmm::{self, AddressSpace, PAGE, USER_BASE, USER_END, USER_SIGCODE};
use crate::user::process;
use crate::user::usermode::{self, EBADF, EFAULT, EINVAL};

const ENOENT: i64 = 2;
const EINTR: i64 = 4;
const ENOMEM: i64 = 12;
const EACCES: i64 = 13;
const ENODEV: i64 = 19;
const ENOTDIR: i64 = 20;
const EISDIR: i64 = 21;
const ERANGE: i64 = 34;
const ENAMETOOLONG: i64 = 36;

// mmap bits (the Linux values, which is what callers pass).
const PROT_READ: u64 = 1;
const PROT_WRITE: u64 = 2;
const PROT_EXEC: u64 = 4;
const MAP_SHARED: u64 = 1;
const MAP_PRIVATE: u64 = 2;
const MAP_FIXED: u64 = 0x10;
const MAP_ANONYMOUS: u64 = 0x20;
const MAP_KNOWN: u64 = MAP_SHARED | MAP_PRIVATE | MAP_FIXED | MAP_ANONYMOUS;

/// Largest single mapping (16 MiB: the 256 MiB machine must survive a
/// program asking for the world; -ENOMEM beyond it).
const MAX_MAP: u64 = 16 << 20;
/// Upper bound of the mmap region: stay clear of the stack at the top of
/// user space (16 KiB + guard, but a megabyte reads better).
const MMAP_LIMIT: u64 = vmm::USER_STACK_TOP - (1 << 20);

fn page_up(x: u64) -> u64 {
    (x + PAGE - 1) & !(PAGE - 1)
}

// ----------------------------------------------------------------- brk

/// `brk(addr)` (syscall 21): set the program break when `addr` is a valid
/// one (between the image end and USER_MMAP_BASE), answer the current
/// break otherwise (Linux: brk(0) is the portable query).  Growth maps
/// zero pages, shrink unmaps whole pages; the value itself may be
/// byte-granular -- the pages are rounded up, like everywhere.
pub fn sys_brk(addr: u64) -> i64 {
    let Some(cur) = process::current() else { return -EFAULT };
    // The break belongs to the process (phase 4.2): the threads of a group
    // move one shared value, kept in the leader's entry.
    let (base, old) = process::brk_bounds();
    let limit = vmm::USER_MMAP_BASE;
    let new = if addr >= base && addr <= limit { addr } else { old };
    if new == old {
        return old as i64;
    }
    let mut ok = true;
    if new > old {
        // Grow (phase 6: lazy): reserve the rounded-up span as an anonymous
        // VMA -- virtual space only, no PTEs, no frames.  The RAM is
        // consumed on the first touch, through the demand-page fault
        // handler (mem/demand.rs), which is what makes `sbrk`-style heaps
        // pay for what they actually use instead of what they asked for.
        let from = page_up(old);
        let to = page_up(new);
        if to > from {
            let Some(a) = cur.aspace.as_ref() else { return -EFAULT };
            a.vm_insert(crate::mem::vma::Vma {
                start: from,
                end: to,
                w: true,
                x: false,
                locked: false,
                kind: crate::mem::vma::VmaKind::Anon,
            });
        }
    } else {
        // Shrink: unmap the pages the rounded spans stop covering.  With a
        // lazy heap most of them may never have been touched: they simply
        // stop being reserved.  Swap entries and resident pages are both
        // released (and the RSS adjusted) by the counted unmap.
        let from = page_up(new);
        let to = page_up(old);
        if to > from {
            let Some(a) = cur.aspace.as_mut() else { return -EFAULT };
            // SAFETY: syscall context, our CR3 is live.
            let (mapped, resident, swapped) = unsafe { a.unmap_counted(from, to - from) };
            ok = mapped;
            cur.rss_pages = cur.rss_pages.saturating_sub(resident);
            cur.swap_pages = cur.swap_pages.saturating_sub(swapped);
            a.vm_remove_range(from, to);
        }
    }
    if ok {
        process::set_brk(new);
        new as i64
    } else {
        old as i64 // the Unix answer to a brk that cannot happen
    }
}

// ----------------------------------------------------------------- mmap

/// `mmap(addr, len, prot, flags, fd, off)` (syscall 22).  Six arguments
/// (r10 / r8 / r9 carry 4..6).  Returns the mapping address or -errno;
/// see the header for the supported subset.
pub fn sys_mmap(a: [u64; 6]) -> i64 {
    let (addr, len, prot, mut flags, fd, off) = (a[0], a[1], a[2], a[3], a[4], a[5]);

    if len == 0 {
        return -EINVAL;
    }
    // A DRM buffer (a dumb buffer can be 64 MiB) is not bound by the file /
    // anonymous cap: it is bounded by the object itself, checked below.
    let drm_file = if flags & MAP_ANONYMOUS == 0 { crate::user::fd::drm_file_of(fd as usize) } else { None };
    // Size caps.  An *eager* mapping (a file, or MAP_SHARED anonymous) pays
    // its frames at mmap time, so it keeps the small historical cap.  A
    // private anonymous mapping is fully lazy (phase 6): the syscall only
    // reserves virtual space -- a VMA, no PTEs, no frames -- and the RAM is
    // consumed at the first touch, where the demand path, reclaim and the
    // OOM killer still gate it.  mlibc's allocator maps each big arena
    // slightly larger than the malloc size (chunk header + granularity),
    // so malloc(16 MiB) asks AnonAllocate for more than 16 MiB: under the
    // old flat cap its very first 16 MiB chunk panicked
    // ("__ensure(!sysdep<AnonAllocate>(length, &ptr)) failed") with
    // gigabytes of free RAM and nothing resident.
    const MAX_LAZY_MAP: u64 = 1 << 30; // 1 GiB of *virtual* per reservation
    let eager = flags & MAP_ANONYMOUS == 0 || flags & MAP_SHARED != 0;
    let cap = if eager { MAX_MAP } else { MAX_LAZY_MAP };
    if len > cap && drm_file.is_none() {
        return -ENOMEM;
    }
    if flags & !MAP_KNOWN != 0 {
        return -EINVAL; // unknown bits: refuse rather than guess
    }
    if flags & (MAP_SHARED | MAP_PRIVATE) == 0
        || flags & (MAP_SHARED | MAP_PRIVATE) == (MAP_SHARED | MAP_PRIVATE)
    {
        return -EINVAL; // exactly one of the two, POSIX says
    }
    if prot == 0 && flags & MAP_ANONYMOUS == 0 {
        return -EINVAL; // PROT_NONE of a file: nothing to fill the page with
    }
    if prot & !(PROT_READ | PROT_WRITE | PROT_EXEC) != 0 {
        return -EINVAL; // unknown protection bits: refuse rather than guess
    }
    // W+X is for private anonymous memory only (a JIT's code cache).  File,
    // shared and device mappings keep W^X, as does the ELF loader.
    if prot & PROT_WRITE != 0
        && prot & PROT_EXEC != 0
        && (flags & MAP_ANONYMOUS == 0 || flags & MAP_PRIVATE == 0)
    {
        return -EACCES;
    }
    let w = prot & PROT_WRITE != 0;
    let x = prot & PROT_EXEC != 0;
    if let Some(f) = drm_file {
        return mmap_drm(&f, addr, len, w, flags, off);
    }
    // The loader's reservation idiom (phase 6: fully lazy): anonymous
    // PROT_NONE reserves a VMA with kind None -- no PTEs, no frames, any
    // user access SIGSEGVs; `mprotect` turns the reservation anonymous
    // (its pages then fault in), `mmap` MAP_FIXED over it replaces it.
    let len = page_up(len);

    // ---- the fd side first (mmap of a file): resolve it before any
    // address-space borrowing, so the two never overlap.
    let mut file: Option<usize> = None; // the VFS slot of a file mapping
    let mut backed = len; // bytes with frames; a file's tail past EOF has none
    if flags & MAP_ANONYMOUS == 0 {
        if flags & MAP_SHARED != 0 {
            // The file's own frames go into the caller (tmpfs only: any
            // other file system has no page cache to share through).  A
            // read-only mapping cannot observe write sharing anyway, so
            // when the filesystem has no shared frames (ext4 ...) serve it
            // through the eager private file path below (imlib2's
            // mmap(PROT_READ, MAP_SHARED) is the motivating client).
            let r = mmap_shared_file(addr, len, prot, flags, fd, off);
            if r != -ENODEV || prot & PROT_WRITE != 0 {
                return r;
            }
            flags = (flags & !MAP_SHARED) | MAP_PRIVATE;
        }
        if off & (PAGE - 1) != 0 {
            return -EINVAL;
        }
        let desc = match crate::user::fd::desc_of(fd as usize) {
            Some(d) => d,
            None => return -EBADF,
        };
        if desc.flags() & O_READ == 0 {
            return -EACCES; // not opened for reading
        }
        match crate::user::fd::vfs_slot_of(&desc) {
            Some(slot) => file = Some(slot),
            None => return -ENODEV, // a device / pipe: nothing to map
        }
        let st = match crate::fs::fsys::vfs().fstat(file.unwrap()) {
            Ok(s) => s,
            Err(_) => return -ENODEV, // the description went stale mid-call
        };
        if st.ftype == FileType::Dir {
            return -EISDIR;
        }
        backed = page_up(st.size.saturating_sub(off)).min(len);
    }

    // ---- where: MAP_FIXED pins, otherwise first-fit above the base.
    let Some(cur) = process::current() else { return -EFAULT };
    let Some(aspace) = cur.aspace.as_mut() else { return -EFAULT };
    let start = if flags & MAP_FIXED != 0 {
        if addr & (PAGE - 1) != 0 {
            return -EINVAL;
        }
        // Whatever was there goes first (Linux semantics) -- resident pages
        // and swap entries alike; the RSS follows what actually left.
        // SAFETY: syscall context, our CR3 is live.
        let (_ok, resident, swapped) = unsafe { aspace.unmap_counted(addr, len) };
        cur.rss_pages = cur.rss_pages.saturating_sub(resident);
        cur.swap_pages = cur.swap_pages.saturating_sub(swapped);
        aspace.vm_remove_range(addr, addr + len);
        addr
    } else {
        let mut v = vmm::USER_MMAP_BASE;
        loop {
            if v + len > MMAP_LIMIT {
                return -ENOMEM; // no gap big enough
            }
            // Both records matter here: resident pages (the PTEs) *and*
            // lazy reservations (the VMAs, which have no PTEs to probe).
            if aspace.range_free(v, len) && !aspace.vm_overlaps(v, len) {
                break;
            }
            v += PAGE; // a first-fit probe: fine for pages of small maps
        }
        v
    };
    if start & (PAGE - 1) != 0 || start < vmm::USER_BASE || start + len > MMAP_LIMIT {
        return -ENOMEM;
    }
    // The signal-return trampoline page is kernel-promise territory: a
    // mapping over it would break every future handler return.
    let sig_lo = vmm::USER_SIGCODE & !(PAGE - 1);
    if start < sig_lo + PAGE && start + len > sig_lo {
        return -ENOMEM;
    }

    // ---- the pages (phase 6: demand paging / lazy allocation).
    // Anonymous *private* mappings are lazy: a VMA reservation only -- no
    // PTEs, no frames, no PMM margin to keep.  The RAM is consumed on the
    // first touch, through the demand-page fault handler (mem/demand.rs);
    // this is what lets a program reserve an arena and pay only for what
    // it uses.  `PROT_NONE` reservations (the loader idiom) are the same
    // thing with kind None: nothing faults in until `mprotect` upgrades it.
    // Shared anonymous mappings and file mappings stay eager: their frames
    // must exist / be filled before the mapping is handed out.
    let pages = len / PAGE;
    if flags & MAP_ANONYMOUS != 0 && file.is_none() {
        let kind = if prot == 0 {
            crate::mem::vma::VmaKind::None
        } else {
            crate::mem::vma::VmaKind::Anon
        };
        if flags & MAP_SHARED != 0 && kind == crate::mem::vma::VmaKind::Anon {
            // MAP_SHARED anonymous: every mapper sees the same zero pages,
            // which the eager path provides (and fork shares via the PTEs).
            if !crate::mem::reclaim::ensure_free(pages) {
                return -ENOMEM;
            }
            if !aspace.alloc_map(start, len, w, x) {
                // SAFETY: syscall context, our CR3 is live.
                unsafe { aspace.unmap(start, len) }; // partial map: undo
                return -ENOMEM;
            }
            cur.rss_pages += pages;
            aspace.vm_insert(crate::mem::vma::Vma {
                start,
                end: start + len,
                w,
                x,
                locked: false,
                kind,
            });
            return start as i64;
        }
        // Fully lazy: virtual space reserved, RAM untouched.
        aspace.vm_insert(crate::mem::vma::Vma { start, end: start + len, w, x, locked: false, kind });
        return start as i64;
    }
    // Eager path (a file mapping): the PMM margin covers the fill's page
    // tables too.  Reclaim makes room if the margin is gone.
    let pages = backed / PAGE;
    if !crate::mem::reclaim::ensure_free(pages) {
        return -ENOMEM;
    }
    // A file mapping is filled through the kernel alias (write with
    // force), so the pages can carry the *asked* protection from the
    // start -- no reprotect pass, no window of writable rodata.
    if backed != 0 && !aspace.alloc_map(start, backed, w, x) {
        // SAFETY: syscall context, our CR3 is live.
        unsafe { aspace.unmap(start, backed) }; // partial map: undo
        return -ENOMEM;
    }

    // ---- the file fill: chunked pread (never touching the fd offset),
    // zeros beyond EOF.
    if let Some(slot) = file {
        let vfs = crate::fs::fsys::vfs();
        let Some(mut chunk) = crate::user::fd::bulk_buf(backed as usize) else {
            // SAFETY: syscall context, our CR3 is live.
            unsafe { aspace.unmap(start, backed) };
            return -ENOMEM;
        };
        let mut pos = 0u64;
        while pos < backed {
            let n = (backed - pos).min(chunk.len() as u64) as usize;
            let got = match vfs.pread(slot, off + pos, &mut chunk[..n]) {
                Ok(0) => break, // EOF: the rest of the mapping stays zero
                Ok(k) => k,
                Err(_) => {
                    // SAFETY: syscall context, our CR3 is live.
                    unsafe { aspace.unmap(start, backed) };
                    return -ENOMEM; // the fill failed: no half-mapped file
                }
            };
            if !aspace.write(start + pos, &chunk[..got], true) {
                // SAFETY: syscall context, our CR3 is live.
                unsafe { aspace.unmap(start, backed) };
                return -EFAULT;
            }
            pos += got as u64;
        }
    }
    // The eager pages are resident from here: charge them (the fault path
    // charges the lazy ones when they appear).
    cur.rss_pages += pages;
    if backed < len {
        aspace.vm_insert(crate::mem::vma::Vma {
            start: start + backed,
            end: start + len,
            w,
            x,
            locked: false,
            kind: crate::mem::vma::VmaKind::Bus,
        });
    }
    start as i64
}

/// Where a mapping of `len` bytes goes: `MAP_FIXED` pins (replacing whatever
/// was there), otherwise first-fit above the mmap base.  The same placement
/// rules as `sys_mmap`'s anonymous path.
fn place_mapping(aspace: &mut AddressSpace, addr: u64, len: u64, flags: u64) -> Result<u64, i64> {
    let start = if flags & MAP_FIXED != 0 {
        if addr & (PAGE - 1) != 0 {
            return Err(-EINVAL);
        }
        // SAFETY: syscall context, our CR3 is live.
        unsafe { aspace.unmap(addr, len) };
        aspace.vm_remove_range(addr, addr + len);
        addr
    } else {
        let mut v = vmm::USER_MMAP_BASE;
        loop {
            if v + len > MMAP_LIMIT {
                return Err(-ENOMEM);
            }
            // Resident pages and lazy reservations both block the gap.
            if aspace.range_free(v, len) && !aspace.vm_overlaps(v, len) {
                break;
            }
            v += PAGE;
        }
        v
    };
    if start & (PAGE - 1) != 0 || start < vmm::USER_BASE || start + len > MMAP_LIMIT {
        return Err(-ENOMEM);
    }
    let sig_lo = vmm::USER_SIGCODE & !(PAGE - 1);
    if start < sig_lo + PAGE && start + len > sig_lo {
        return Err(-ENOMEM);
    }
    Ok(start)
}

/// `mmap(MAP_SHARED)` of a file (phase 2.2 for Xorg): map the file's own
/// frames into the caller, so every mapper -- and `read` / `write` on the
/// descriptor -- sees the same bytes.
///
/// Only a file system whose data lives in RAM frames can do it (tmpfs, which
/// is what /dev/shm and memfd are); the others answer -ENODEV, and sys_mmap
/// retries a read-only request as a private mapping.  Like the DRM
/// mapping above, each page gets one more `cow` reference (the file keeps its
/// own) and a SHARED PTE, so `fork` keeps parent and child on the same frame;
/// `munmap` / exit release the references, and a file truncated, unlinked or
/// closed while mapped hands its frames over to the last unmap.
///
/// Differences from Linux, on purpose: the range must lie inside the file
/// when mapping (no SIGBUS machinery: -EINVAL past the end), a later
/// truncate leaves existing mappings on their (now private) frames, and a
/// shared mapping is never executable.
fn mmap_shared_file(addr: u64, len: u64, prot: u64, flags: u64, fd: u64, off: u64) -> i64 {
    if off & (PAGE - 1) != 0 {
        return -EINVAL;
    }
    if prot & PROT_EXEC != 0 {
        return -EACCES;
    }
    let desc = match crate::user::fd::desc_of(fd as usize) {
        Some(d) => d,
        None => return -EBADF,
    };
    let fl = desc.flags();
    if fl & O_READ == 0 {
        return -EACCES; // not opened for reading (POSIX, even for PROT_WRITE)
    }
    let w = prot & PROT_WRITE != 0;
    if w && fl & O_WRITE == 0 {
        return -EACCES; // a writable shared mapping needs a writable file
    }
    let Some(slot) = crate::user::fd::vfs_slot_of(&desc) else { return -ENODEV };
    let vfs = crate::fs::fsys::vfs();
    let st = match vfs.fstat(slot) {
        Ok(s) => s,
        Err(_) => return -ENODEV,
    };
    if st.ftype == FileType::Dir {
        return -EISDIR;
    }
    let len = page_up(len);
    let first = off / PAGE;
    let n = len / PAGE;
    let Some(last) = first.checked_add(n) else { return -EINVAL };
    if last > page_up(st.size) / PAGE {
        return -EINVAL; // beyond the end of the file
    }
    let Some(cur) = process::current() else { return -EFAULT };
    let Some(aspace) = cur.aspace.as_mut() else { return -EFAULT };
    let start = match place_mapping(aspace, addr, len, flags) {
        Ok(s) => s,
        Err(e) => return e,
    };
    // Page tables are the only fresh memory this needs (the frames exist
    // already, or the file allocates them on first touch below).
    let free = crate::mem::pmm::stats_snapshot().free_pages.load(core::sync::atomic::Ordering::Relaxed);
    if free < 64 + n / 512 {
        return -ENOMEM;
    }
    for i in 0..n {
        let phys = match vfs.file_page(slot, first + i) {
            Ok(p) => p,
            Err(e) => {
                // SAFETY: syscall context, our CR3 is live.
                unsafe { aspace.unmap(start, len) };
                return match e {
                    crate::fs::vfs::FsError::Unsupported => -ENODEV,
                    crate::fs::vfs::FsError::NoSpace => -ENOMEM,
                    _ => -EINVAL,
                };
            }
        };
        if !crate::mem::cow::track(phys) {
            unsafe { aspace.unmap(start, len) };
            return -ENOMEM;
        }
        if !aspace.map_page_shared(start + i * PAGE, phys, w) {
            let _ = crate::mem::cow::release(phys); // this page never got mapped
            unsafe { aspace.unmap(start, len) };
            return -ENOMEM;
        }
    }
    cur.rss_pages += n;
    start as i64
}

/// `mmap` of a DRM fd: map the pages of a GEM object (found through the fake
/// offset `DRM_IOCTL_MODE_MAP_DUMB` returned) into the caller, MAP_SHARED.
///
/// Every page gets one more `cow` reference (the object keeps its own), and
/// is mapped with the SHARED PTE bit so `fork` neither COWs nor copies it:
/// parent and child keep drawing into the same buffer.  `munmap` and exit
/// release the references through the ordinary path; a buffer closed while
/// still mapped lives until the last unmap.
fn mmap_drm(file: &alloc::rc::Rc<crate::drm::DrmFile>, addr: u64, len: u64, w: bool, flags: u64, off: u64) -> i64 {
    // Linux's GEM mmap needs a shared mapping, never executable (the W^X
    // check above already refused W+X; refuse X alone for device memory).
    if flags & MAP_SHARED == 0 || off & (PAGE - 1) != 0 {
        return -EINVAL;
    }
    let len = page_up(len);
    let Some((gem, inner)) = crate::drm::mmap_lookup(file, off) else { return -EINVAL };
    if inner as u64 + len > (gem.page_count() as u64) * PAGE {
        return -EINVAL; // beyond the end of the object
    }
    let Some(cur) = process::current() else { return -EFAULT };
    let Some(aspace) = cur.aspace.as_mut() else { return -EFAULT };
    let start = if flags & MAP_FIXED != 0 {
        if addr & (PAGE - 1) != 0 {
            return -EINVAL;
        }
        // SAFETY: syscall context, our CR3 is live.
        unsafe { aspace.unmap(addr, len) };
        addr
    } else {
        let mut v = vmm::USER_MMAP_BASE;
        loop {
            if v + len > MMAP_LIMIT {
                return -ENOMEM;
            }
            if aspace.range_free(v, len) {
                break;
            }
            v += PAGE;
        }
        v
    };
    if start & (PAGE - 1) != 0 || start < vmm::USER_BASE || start + len > MMAP_LIMIT {
        return -ENOMEM;
    }
    let sig_lo = vmm::USER_SIGCODE & !(PAGE - 1);
    if start < sig_lo + PAGE && start + len > sig_lo {
        return -ENOMEM;
    }
    let first = inner / PAGE as usize;
    let n = (len / PAGE) as usize;
    for i in 0..n {
        let Some(phys) = gem.page_phys(first + i) else {
            // SAFETY: syscall context, our CR3 is live.
            unsafe { aspace.unmap(start, len) };
            return -EINVAL;
        };
        if !crate::mem::cow::track(phys) {
            unsafe { aspace.unmap(start, len) };
            return -ENOMEM;
        }
        if !aspace.map_page_shared(start + i as u64 * PAGE, phys, w) {
            let _ = crate::mem::cow::release(phys); // this page never got mapped
            unsafe { aspace.unmap(start, len) };
            return -ENOMEM;
        }
    }
    start as i64
}

// ---------------------------------------------------------------- munmap

/// `munmap(addr, len)` (syscall 23): give the pages back.  A page-aligned
/// `addr` is required, the length is rounded up, absent pages inside the
/// range are skipped -- like on Linux, unmapping a hole is not an error.
pub fn sys_munmap(addr: u64, len: u64) -> i64 {
    if len == 0 {
        return 0;
    }
    if addr & (PAGE - 1) != 0 {
        return -EINVAL;
    }
    let Some(cur) = process::current() else { return -EFAULT };
    let Some(aspace) = cur.aspace.as_mut() else { return -EFAULT };
    let cr3 = aspace.cr3();
    // SAFETY: syscall context, our CR3 is live.  The counted unmap releases
    // resident pages and swap entries alike; the VMA list forgets the lazy
    // reservations (which have no PTEs to unmap).
    let (ok, resident, swapped) = unsafe { aspace.unmap_counted(addr, len) };
    if ok {
        aspace.vm_remove_range(addr, addr + len);
        cur.rss_pages = cur.rss_pages.saturating_sub(resident);
        cur.swap_pages = cur.swap_pages.saturating_sub(swapped);
        crate::user::shm::on_unmap(cr3, addr, len);
        0
    } else {
        -EINVAL
    }
}

// ------------------------------------------------------------ chdir/getcwd

/// `chdir(path)` (syscall 24): the process's own cwd (process.rs) --
/// verified to be a directory first, like everywhere.
pub fn sys_chdir(path_p: u64) -> i64 {
    let got: Result<String, i64> = {
        let Some(cur) = process::current() else { return -EFAULT };
        let Some(aspace): Option<&AddressSpace> = cur.aspace.as_ref() else { return -EFAULT };
        match crate::user::syscall::read_user_cstr(aspace, path_p, 255) {
            Ok(v) => match String::from_utf8(v) {
                Ok(s) => Ok(s),
                Err(_) => Err(-ENOENT), // like execve: a non-utf8 path is a no-such-file
            },
            Err(-7) => Err(-ENAMETOOLONG),
            Err(e) => Err(e),
        }
    };
    let path = match got {
        Ok(p) => p,
        Err(e) => return e,
    };
    if path.is_empty() {
        return -ENOENT;
    }
    let abs = process::abs_current(&path);
    match crate::fs::fsys::vfs().stat(&abs) {
        Ok(st) if st.ftype == FileType::Dir => {
            let Some(cur) = process::current() else { return -EFAULT };
            cur.cwd = abs;
            0
        }
        Ok(_) => -ENOTDIR,
        Err(e) => -crate::user::fd::fs_errno(e),
    }
}

/// `chroot(path)` (syscall 158): what "/" means from now on for this process
/// and its children.  Root only (-EPERM).  As on Linux the cwd does not move:
/// the caller follows with chdir("/").
pub fn sys_chroot(path_p: u64) -> i64 {
    let abs = match crate::user::fd::user_path(path_p) {
        Ok(p) => p,
        Err(e) => return e,
    };
    match crate::fs::fsys::vfs().stat(&abs) {
        Ok(st) if st.ftype == FileType::Dir => {}
        Ok(_) => return -ENOTDIR,
        Err(e) => return -crate::user::fd::fs_errno(e),
    }
    // The root is compared with resolved paths: no symlink may stay in it.
    let real = match crate::fs::fsys::vfs().real_path(&abs) {
        Ok(p) => p,
        Err(e) => return -crate::user::fd::fs_errno(e),
    };
    let Some(cur) = process::current() else { return -EFAULT };
    if cur.cred.euid != 0 {
        return -1; // EPERM
    }
    let root = if real == "/" { String::new() } else { real };
    // One root per process: every thread of the group moves.
    process::for_siblings(|p| p.root = root.clone());
    cur.root = root;
    0
}

/// `getcwd(buf, size)` (syscall 25): the absolute cwd, NUL-terminated;
/// returns its length including the NUL (the raw-Linux contract), or
/// -ERANGE / -EFAULT.
pub fn sys_getcwd(buf: u64, size: u64) -> i64 {
    let cwd = {
        let Some(cur) = process::current() else { return -EFAULT };
        if cur.cwd.is_empty() { String::from("/") } else { cur.cwd.clone() }
    };
    // Inside a chroot: the path from the new root, or -ENOENT when the cwd was
    // left outside of it (glibc's answer to the kernel's "(unreachable)").
    let Some(cwd) = process::visible_path(&cwd) else { return -2 };
    let need = cwd.len() + 1;
    if (size as usize) < need {
        return -ERANGE;
    }
    let mut bytes = Vec::with_capacity(need);
    bytes.extend_from_slice(cwd.as_bytes());
    bytes.push(0);
    let Some(cur) = process::current() else { return -EFAULT };
    let Some(aspace): Option<&AddressSpace> = cur.aspace.as_ref() else { return -EFAULT };
    if !aspace.ensure_writable(buf) || !aspace.write(buf, &bytes, false) {
        return -EFAULT;
    }
    need as i64
}

// ----------------------------------------------------------------- uname

/// `uname(buf)` (syscall 35): the 6 x 65-byte utsname (sysname, nodename,
/// release, version, machine, domainname).  Every field comes from
/// lib/uts.rs -- the crate version, the build number and date build.rs
/// stamps, the node name (`hostname=` on the command line) -- the shape
/// `uname -a` has on Linux.
pub fn sys_uname(buf: u64) -> i64 {
    use crate::lib::uts;

    // struct utsname: six fields of 65 bytes each.
    const FIELD_SIZE: usize = 65;
    const FIELD_COUNT: usize = 6;

    let nodename = uts::nodename();
    let fields: [&str; FIELD_COUNT] = [
        uts::SYSNAME,
        &nodename,
        uts::RELEASE,
        uts::VERSION,
        uts::MACHINE,
        uts::DOMAINNAME,
    ];

    let mut out = [0u8; FIELD_SIZE * FIELD_COUNT];

    for (i, field) in fields.iter().enumerate() {
        let bytes = field.as_bytes();
        let len = bytes.len().min(FIELD_SIZE - 1);

        let offset = i * FIELD_SIZE;
        out[offset..offset + len].copy_from_slice(&bytes[..len]);
        // The remaining bytes are already zero, including the NUL terminator.
    }

    let Some(cur) = process::current() else {
        return -EFAULT;
    };

    let Some(aspace): Option<&AddressSpace> = cur.aspace.as_ref() else {
        return -EFAULT;
    };

    if !aspace.ensure_writable(buf) || !aspace.write(buf, &out, false) {
        return -EFAULT;
    }

    0
}

// ------------------------------------------------------------- arch_prctl

/// `arch_prctl` codes (the Linux x86-64 values, which are what a mlibc
/// port's thread-area setup passes).
pub const ARCH_SET_GS: u64 = 0x1001;
pub const ARCH_SET_FS: u64 = 0x1002;
pub const ARCH_GET_FS: u64 = 0x1003;
pub const ARCH_GET_GS: u64 = 0x1004;

/// `arch_prctl(code, addr)` (syscall 36, phase 3.2): the FS/GS base pair a
/// thread's TLS lives on -- the x86-64 way, what a mlibc port's
/// `set_thread_area` boils down to.  SET_FS installs the user FS base (the
/// MSR is live at once: the caller is the running process; the per-process
/// value is switched with it, `fork` copies it and `execve` clears it);
/// SET_GS installs the user GS base, which lives in the swapgs shadow slot
/// (IA32_KERNEL_GS_BASE) while the kernel runs.  GET_* hands the current
/// value back through `addr`.  Bases must live in user space -- a TLS
/// pointer into kernel territory would be a loaded gun.
pub fn sys_arch_prctl(code: u64, addr: u64) -> i64 {
    let Some(cur) = process::current() else { return -EFAULT };
    match code {
        ARCH_SET_FS | ARCH_SET_GS => {
            if addr != 0 && !(USER_BASE..USER_END).contains(&addr) {
                return -EINVAL;
            }
            if code == ARCH_SET_FS {
                cur.fs_base = addr;
                // Live at once: the caller is the running process.
                usermode::set_fs_base(addr);
            } else {
                cur.gs_base = addr;
                // The architecture decides where the user GS base lives while
                // the kernel runs (x86: the swapgs shadow slot).
                usermode::set_user_gs_base(addr);
            }
            0
        }
        ARCH_GET_FS | ARCH_GET_GS => {
            let val = if code == ARCH_GET_FS { cur.fs_base } else { cur.gs_base };
            let Some(aspace): Option<&AddressSpace> = cur.aspace.as_ref() else { return -EFAULT };
            if !aspace.ensure_writable(addr) || !aspace.write(addr, &val.to_le_bytes(), false) {
                return -EFAULT;
            }
            0
        }
        _ => -EINVAL, // the FSIF / MPX / CET family: not here
    }
}

// --------------------------------------------------------------- mprotect

/// `mprotect(addr, len, prot)` (syscall 40, phase 3.2): change the
/// protection of mapped pages -- mmap's cousin, what a libc's RELRO pass
/// and a mlibc port's `sys_vm_protect` need.  The prot bits are mmap's;
/// PROT_NONE keeps the data but makes any access fault (guard pages).  W+X
/// is granted on anonymous reservations only (never the main stack, the
/// image or a file mapping).  Every page of the range must be mapped or
/// reserved (-ENOMEM, like Linux); the signal trampoline page is locked r-x
/// forever -- a writable trampoline would let a program forge sigreturn
/// frames.  See vmm::AddressSpace::mprotect for the COW-aware walk.
pub fn sys_mprotect(addr: u64, len: u64, prot: u64) -> i64 {
    const PROT_KNOWN: u64 = PROT_READ | PROT_WRITE | PROT_EXEC;
    if prot & !PROT_KNOWN != 0 {
        return -EINVAL; // unknown bits: refuse rather than guess
    }
    if len == 0 {
        return 0; // aligned and empty: nothing to ask, nothing to fail
    }
    if addr & (PAGE - 1) != 0 {
        return -EINVAL;
    }
    if len > MMAP_LIMIT {
        return -ENOMEM;
    }
    let len = page_up(len);
    let Some(end) = addr.checked_add(len) else { return -ENOMEM };
    // The kernel-promise page is not negotiable.
    let sig_lo = USER_SIGCODE & !(PAGE - 1);
    if addr < sig_lo + PAGE && end > sig_lo {
        return -EACCES;
    }
    let Some(cur) = process::current() else { return -EFAULT };
    let Some(aspace) = cur.aspace.as_mut() else { return -EFAULT };
    let (w, x) = (prot & PROT_WRITE != 0, prot & PROT_EXEC != 0);
    let stack_lo = vmm::USER_STACK_TOP - crate::user::elf::ELF_STACK_SIZE;
    // Check the whole range before changing anything.  A page counts when a
    // VMA reserves it or a leaf PTE (present or swapped) records it.
    let mut v = addr;
    while v < end {
        let vma = aspace.vm_find(v);
        if vma.is_none() && !aspace.pte_raw(v).map_or(false, |(_, e)| e != 0) {
            return -ENOMEM; // a hole in the range
        }
        if w && x && (vma.map_or(true, |m| m.kind == crate::mem::vma::VmaKind::Bus) || v >= stack_lo) {
            return -EACCES;
        }
        v += PAGE;
    }
    aspace.vm_set_prot(addr, end, w, x, prot == 0);
    // SAFETY: syscall context, our CR3 is live (the walk needs it for the
    // COW resolution and the invlpg's).
    if unsafe { aspace.mprotect(addr, len, w, x, prot == 0, true) } {
        0
    } else {
        -ENOMEM // a COW copy that could not be made
    }
}

// ---------------------------------------------------------- msync, mremap

/// `msync(addr, len, flags)` (syscall 165).  The only writable shared file
/// mappings are of tmpfs files, whose frames *are* the file: there is nothing
/// to write back, so this checks its arguments like Linux and answers 0.
pub fn sys_msync(addr: u64, len: u64, flags: u64) -> i64 {
    const MS_ASYNC: u64 = 1;
    const MS_INVALIDATE: u64 = 2;
    const MS_SYNC: u64 = 4;
    if flags & !(MS_ASYNC | MS_INVALIDATE | MS_SYNC) != 0
        || flags & (MS_ASYNC | MS_SYNC) == (MS_ASYNC | MS_SYNC)
        || addr & (PAGE - 1) != 0
    {
        return -EINVAL;
    }
    if len == 0 {
        return 0;
    }
    match lock_range(addr, len) {
        Some((s, e)) if range_mapped(s, e) => 0,
        _ => -ENOMEM,
    }
}

/// `mremap(old, old_len, new_len, flags, new_addr)` (syscall 166): shrink in
/// place, grow in place when the space after is free, else (MREMAP_MAYMOVE)
/// move.  Only private anonymous memory grows or moves; the pages are copied,
/// the untouched ones stay lazy.  Other mappings answer -ENOMEM.
pub fn sys_mremap(old: u64, old_len: u64, new_len: u64, flags: u64, new_addr: u64) -> i64 {
    use crate::mem::vma::{Vma, VmaKind};
    const MAYMOVE: u64 = 1;
    const FIXED: u64 = 2;
    if old & (PAGE - 1) != 0 || flags & !(MAYMOVE | FIXED) != 0 || flags & (MAYMOVE | FIXED) == FIXED {
        return -EINVAL;
    }
    if old_len == 0 || new_len == 0 || old_len > 1 << 30 || new_len > 1 << 30 {
        return if old_len > 1 << 30 || new_len > 1 << 30 { -ENOMEM } else { -EINVAL };
    }
    let (old_len, new_len) = (page_up(old_len), page_up(new_len));
    let fixed = flags & FIXED != 0;
    if fixed && (new_addr & (PAGE - 1) != 0 || (new_addr < old + old_len && old < new_addr + new_len)) {
        return -EINVAL;
    }
    match lock_range(old, old_len) {
        Some((s, e)) if range_mapped(s, e) => {}
        _ => return -EFAULT,
    }
    if new_len == old_len && !fixed {
        return old as i64;
    }
    if new_len < old_len && !fixed {
        let r = sys_munmap(old + new_len, old_len - new_len);
        return if r < 0 { r } else { old as i64 };
    }
    let Some(cur) = process::current() else { return -EFAULT };
    let Some(aspace) = cur.aspace.as_mut() else { return -EFAULT };
    let vma = match aspace.vm_find(old) {
        Some(v) if v.kind == VmaKind::Anon && aspace.vm_covered(old, old + old_len) => v,
        _ => return -ENOMEM,
    };
    let end = old + old_len;
    let more = new_len.saturating_sub(old_len);
    if !fixed && old + new_len <= MMAP_LIMIT && aspace.range_free(end, more) && !aspace.vm_overlaps(end, more) {
        aspace.vm_insert(Vma { start: end, end: old + new_len, ..vma });
        return old as i64;
    }
    if flags & MAYMOVE == 0 {
        return -ENOMEM;
    }
    let to = match place_mapping(aspace, new_addr, new_len, if fixed { MAP_FIXED } else { 0 }) {
        Ok(a) => a,
        Err(e) => return e,
    };
    aspace.vm_insert(Vma { start: to, end: to + new_len, w: true, ..vma });
    let Some(mut page) = crate::user::fd::bulk_buf(PAGE as usize) else {
        aspace.vm_remove_range(to, to + new_len);
        return -ENOMEM;
    };
    let mut off = 0;
    while off < old_len.min(new_len) {
        // No entry at all: never touched, still reads as zeros at the new place.
        if aspace.pte_raw(old + off).map_or(false, |(_, pte)| pte != 0)
            && !(aspace.read(old + off, &mut page) && aspace.write(to + off, &page, false))
        {
            let _ = sys_munmap(to, new_len);
            return -ENOMEM;
        }
        off += PAGE;
    }
    if !vma.w || vma.x {
        let prot = PROT_READ | if vma.w { PROT_WRITE } else { 0 } | if vma.x { PROT_EXEC } else { 0 };
        let _ = sys_mprotect(to, new_len, prot);
    }
    let _ = sys_munmap(old, old_len);
    to as i64
}

// ---------------------------------------------------------- clock_gettime

/// Unix nanoseconds at the clock's zero (boot): the RTC's reading, taken
/// once on first use, minus the monotonic time at which it was taken.  0
/// when the RTC had nothing sane to say -- realtime then runs off the
/// monotonic clock alone (there is no NTP here).  The anchor is the RTC's
/// whole second: realtime is right to a second at best, with nanosecond
/// *resolution*.
static RTC_ZERO_NS: AtomicU64 = AtomicU64::new(0);
static RTC_READ: AtomicBool = AtomicBool::new(false);

/// Nanoseconds since the epoch: the RTC anchor plus the monotonic clock.
/// (`pub(crate)`: a CLOCK_REALTIME timerfd reads it, user/fd/timerfd.rs.)
pub(crate) fn realtime_ns() -> u64 {
    if !RTC_READ.load(Ordering::Acquire) {
        // The CMOS reads must not be stretched by a tick storm: mask them.
        let flags = crate::arch::irq::save_disable();
        if let Some(dt) = crate::arch::rtc::read() {
            // Anchor on the moment of the read, not on boot: realtime
            // before 3.5.1 was the RTC plus the uptime *at that point of
            // the first call*, i.e. ahead by however long the first caller
            // took to show up.
            let unix_ns = unix_ms(&dt) * 1_000_000;
            RTC_ZERO_NS.store(unix_ns.saturating_sub(crate::arch::clock::now_ns()), Ordering::Relaxed);
        }
        RTC_READ.store(true, Ordering::Release);
        // SAFETY: flags came from cli_save on this stack.
        unsafe { crate::arch::irq::restore(flags) };
    }
    RTC_ZERO_NS.load(Ordering::Relaxed) + crate::arch::clock::now_ns()
}

/// `realtime_ns` if something already asked for it, None while the RTC has
/// not been read (early boot).
pub(crate) fn realtime_started() -> Option<u64> {
    if RTC_READ.load(Ordering::Acquire) { Some(realtime_ns()) } else { None }
}

/// `clock_settime(clk, ts)` (syscall 159): move CLOCK_REALTIME.  Root only.
/// The RTC chip itself is not written, so the change lasts until the reboot.
pub fn sys_clock_settime(clk: u64, ts: u64) -> i64 {
    if clk != 0 {
        return -EINVAL;
    }
    let mut b = [0u8; 16];
    if !crate::user::fd::copy_in(ts, 0, &mut b) {
        return -EFAULT;
    }
    let sec = i64::from_le_bytes(b[0..8].try_into().unwrap());
    let nsec = i64::from_le_bytes(b[8..16].try_into().unwrap());
    if !(0..1i64 << 33).contains(&sec) || !(0..1_000_000_000).contains(&nsec) {
        return -EINVAL;
    }
    if process::current().map_or(true, |p| p.cred.euid != 0) {
        return -1; // EPERM
    }
    let _ = realtime_ns(); // the RTC is read once: make it now, not over this
    let now = crate::arch::clock::now_ns();
    let want = sec as u64 * 1_000_000_000 + nsec as u64;
    if want < now {
        return -EINVAL; // before the boot: the anchor is unsigned
    }
    RTC_ZERO_NS.store(want - now, Ordering::Relaxed);
    0
}

/// A DateTime in unix milliseconds (days_from_civil, Howard Hinnant's
/// civil-from-days algorithm run backwards).
fn unix_ms(dt: &crate::arch::rtc::DateTime) -> u64 {
    let (y, m, d) = (dt.year as i64, dt.month as i64, dt.day as i64);
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468; // days since 1970-01-01
    let secs =
        days * 86_400 + dt.hour as i64 * 3_600 + dt.min as i64 * 60 + dt.sec as i64;
    (secs.max(0) * 1000) as u64
}

/// `clock_gettime(clk, ts)` (syscall 43): nanosecond resolution since phase
/// 3.5.1.  CLOCK_MONOTONIC (and its raw / coarse / boottime aliases) is the
/// system clock (hw/clock.rs: the calibrated TSC, the HPET or, failing both,
/// the 10 ms tick count); CLOCK_REALTIME (and its coarse alias) is that
/// clock anchored on the RTC; the two CPUTIME ids are the process's charged
/// ticks, so they stay at the 10 ms the scheduler charges in.  `struct
/// timespec` (i64 sec, i64 nsec) written to `ts`; -EINVAL for a clock we do
/// not keep.
pub fn sys_clock_gettime(clk: u64, ts: u64) -> i64 {
    let ns = match clk {
        0 | 5 => realtime_ns(),                         // REALTIME, REALTIME_COARSE
        1 | 4 | 6 | 7 => crate::arch::clock::now_ns(),    // MONOTONIC & friends
        2 | 3 => {
            // PROCESS / THREAD CPUTIME: the charged ticks (100 Hz -> 10 ms;
            // single-threaded, so the two are the same number).
            let Some(cur) = process::current() else { return -EFAULT };
            cur.used * crate::hw::tick::TICK_NS
        }
        _ => return -EINVAL,
    };
    let pair = [(ns / 1_000_000_000) as i64, (ns % 1_000_000_000) as i64];
    let mut b = [0u8; 16];
    b[0..8].copy_from_slice(&pair[0].to_le_bytes());
    b[8..16].copy_from_slice(&pair[1].to_le_bytes());
    let Some(cur) = process::current() else { return -EFAULT };
    let Some(aspace): Option<&AddressSpace> = cur.aspace.as_ref() else { return -EFAULT };
    if !aspace.ensure_writable(ts) || !aspace.write(ts, &b, false) {
        return -EFAULT;
    }
    0
}

// ---------------------------------------------------------- framebuffer

/// The two framebuffer calls (phase 3.3): the vocabulary a user-space
/// renderer needs, and nothing more.  `fb_info` hands out the geometry and
/// the pixel format of the console surface; `fb_blit` copies a rectangle
/// of caller-packed pixels onto it.  That is deliberately the whole
/// graphics API -- no kernel font, no kernel polygon filler: the program
/// keeps its own back buffer (its malloc, its stride), draws with its own
/// code and sends only the dirty rectangle over, exactly like the kernel
/// cube draws into the surface's back buffer and presents its bounding
/// box.  A shared `/dev/fb` mmap would be the POSIX-shaped answer, but
/// there is no page cache to map through yet (mmap of a file is private
/// and filled); the blit is the honest primitive until then.
///
/// Both calls are PrismOS-only -- POSIX has no word for them -- so the
/// mlibc userland reaches them raw, through pkg/include/prism_raw.h.

/// `fb_info(info)` (syscall 44): fill `struct prism_fb_info` (nine u32
/// words, pkg/include/prism_raw.h) with the console surface's geometry and
/// pixel format.  `-ENODEV` when there is nothing to draw on (the VGA
/// text mode of a BIOS boot), `-EFAULT` for a buffer that will not take
/// the answer.
pub fn sys_fb_info(ptr: u64) -> i64 {
    let Some(words) = crate::console::with_surface(|s| {
        let [(rs, rb), (gs, gb), (bs, bb)] = s.rgb_bits();
        [
            s.w as u32,
            s.h as u32,
            32, // bpp: the only format Surface::new accepts
            rs as u32,
            rb as u32,
            gs as u32,
            gb as u32,
            bs as u32,
            bb as u32,
        ]
    }) else {
        return -ENODEV;
    };
    let mut b = [0u8; 9 * 4];
    for (i, w) in words.iter().enumerate() {
        b[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
    let Some(cur) = process::current() else { return -EFAULT };
    let Some(aspace): Option<&AddressSpace> = cur.aspace.as_ref() else { return -EFAULT };
    if !aspace.ensure_writable(ptr) || !aspace.write(ptr, &b, false) {
        return -EFAULT;
    }
    0
}

/// Largest blit we accept, per side.  The surface itself is at most 48 MiB
/// (gfx.rs), and a caller cannot hold a bigger source than MAX_MAP; this
/// bound just keeps the arithmetic (below) small and honest.
const FB_BLIT_MAX: u64 = 16_384;
/// Widest source stride, bytes: a 16384-pixel row, 4 bytes each.
const FB_BLIT_STRIDE_MAX: u64 = FB_BLIT_MAX * 4;
/// Pixels copied per `aspace.read` chunk: 4 KiB, a tame stack footprint.
const FB_BLIT_CHUNK: usize = 1024;

/// `fb_blit(src, w, h, stride, x, y)` (syscall 45, six arguments like
/// mmap): copy a `w` x `h` rectangle of pixels -- already packed in the
/// framebuffer's own format, `stride` bytes per row -- from the caller's
/// memory onto the console surface at (x, y), clipped on every side.
/// Rows already delivered stay delivered: a source page that turns bad
/// mid-rectangle answers -EFAULT after blitting the good ones, so a
/// renderer that only ever blits its own buffer sees all-or-nothing.
/// 0 on success (an entirely off-screen rectangle included: that is a
/// no-op, not an error).
pub fn sys_fb_blit(a: [u64; 6]) -> i64 {
    let (src, w, h, stride, x, y) = (a[0], a[1], a[2], a[3], a[4], a[5]);
    if w == 0 || h == 0 || w > FB_BLIT_MAX || h > FB_BLIT_MAX {
        return -EINVAL;
    }
    if stride & 3 != 0 || stride < w * 4 || stride > FB_BLIT_STRIDE_MAX {
        return -EINVAL; // not a plausible pixel row
    }
    let Some(cur) = process::current() else { return -EFAULT };
    let Some(aspace): Option<&AddressSpace> = cur.aspace.as_ref() else { return -EFAULT };

    // Clip the destination rectangle against the screen, trimming the
    // source to match: columns cut off the left shift the source's start,
    // the right and bottom edges just drop what falls past them.  The
    // coordinates are clamped to the blit bound first -- a wild x far off
    // screen clips to the same no-op without any arithmetic to go wrong.
    crate::console::with_surface(|s| {
        let (sw, sh) = (s.w as i64, s.h as i64);
        let lim = FB_BLIT_MAX as i64;
        let (x, y) = (x as i64, y as i64); // the caller's bit pattern
        let (x, y) = (x.clamp(-lim, lim), y.clamp(-lim, lim));
        let (mut sx, mut sy) = (0u64, 0u64); // source origin, pixels
        let (mut dx, mut dy) = (x, y); // destination origin
        if dx < 0 {
            sx = (-dx) as u64;
            dx = 0;
        }
        if dy < 0 {
            sy = (-dy) as u64;
            dy = 0;
        }
        let ww = w.saturating_sub(sx).min((sw - dx).max(0) as u64); // columns on screen
        let hh = h.saturating_sub(sy).min((sh - dy).max(0) as u64); // rows on screen
        if ww == 0 || hh == 0 {
            return 0; // nothing on screen: a no-op, not an error
        }
        let mut row = [0u32; FB_BLIT_CHUNK]; // 4-byte aligned by its type
        // SAFETY: `row` is u32-aligned by construction; the byte view
        // spans exactly the array, and outlives the read below.
        let bytes = unsafe {
            core::slice::from_raw_parts_mut(row.as_mut_ptr().cast::<u8>(), row.len() * 4)
        };
        for r in 0..hh {
            let base = src + (sy + r) * stride + sx * 4;
            let mut done = 0u64; // columns delivered of this row
            while done < ww {
                let n = (ww - done).min(FB_BLIT_CHUNK as u64) as usize;
                if !aspace.read(base + done * 4, &mut bytes[..n * 4]) {
                    return -EFAULT; // the good rows above are already on screen
                }
                s.blit_row((dx + done as i64) as i32, (dy + r as i64) as i32, &row[..n]);
                done += n as u64;
            }
        }
        0
    })
    .unwrap_or(-ENODEV) // no surface: the same answer fb_info gives
}

// ------------------------------------------------ phase 3.3: the rest

/// `getppid()` (syscall 49): the parent's pid, 0 for a kernel-born process
/// (init itself: its parent is the kernel).
pub fn sys_getppid() -> i64 {
    process::current().map_or(0, |p| p.ppid) as i64
}

/// `getuid()` (syscall 50) / `getgid()` (syscall 51): there are no users
/// yet -- the fixed root identity every unix boots with, like the roadmap
/// says (permission bits land with phase 3.5).
pub fn sys_getuid() -> i64 {
    crate::user::ident::sys_getuid()
}

/// `getgid()` (syscall 51): see `sys_getuid`.
pub fn sys_getgid() -> i64 {
    crate::user::ident::sys_getgid()
}

/// `umask(mask)` (syscall 52): exchange the file creation mask, answered
/// with the previous one (POSIX).  The mask is applied by `mkdir`; `open`
/// creation keeps the VFS's fixed mode until chmod lands (roadmap 3.4.2).
pub fn sys_umask(mask: u64) -> i64 {
    let Some(cur) = process::current() else { return -EFAULT };
    let old = cur.umask;
    cur.umask = (mask & 0o7777) as u16;
    old as i64
}

// ------------------------------- resource limits, mlock, CPU affinity
//
// The Xorg step (phase 2.4): the calls a stock X server and its libraries make
// at start-up and that must not answer -ENOSYS.  The rules of the limit table
// live in user/rlimit_core.rs (host-tested); here is only the user-memory side.

/// Read `buf.len()` bytes at the user address `p` of the calling process.
fn rl_read_user(p: u64, buf: &mut [u8]) -> bool {
    let Some(cur) = process::current() else { return false };
    let Some(aspace): Option<&AddressSpace> = cur.aspace.as_ref() else { return false };
    aspace.read(p, buf)
}

/// Write `data` at the user address `p` of the calling process.
fn rl_write_user(p: u64, data: &[u8]) -> bool {
    let Some(cur) = process::current() else { return false };
    let Some(aspace): Option<&AddressSpace> = cur.aspace.as_ref() else { return false };
    aspace.ensure_writable(p) && aspace.write(p, data, false)
}

/// `struct rlimit` (two u64: soft, hard) to and from its 16 bytes.
fn rl_pack(l: crate::user::rlimit_core::Rlimit) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[0..8].copy_from_slice(&l.cur.to_le_bytes());
    b[8..16].copy_from_slice(&l.max.to_le_bytes());
    b
}

fn rl_unpack(b: &[u8; 16]) -> crate::user::rlimit_core::Rlimit {
    let mut w = [0u8; 8];
    w.copy_from_slice(&b[0..8]);
    let cur = u64::from_le_bytes(w);
    w.copy_from_slice(&b[8..16]);
    crate::user::rlimit_core::Rlimit { cur, max: u64::from_le_bytes(w) }
}

/// `getrlimit(resource, rlim)` (syscall 117): `-EINVAL` for a resource that
/// does not exist, `-EFAULT` for a buffer that will not take the answer.
pub fn sys_getrlimit(res: u64, rlim_p: u64) -> i64 {
    let Some(cur) = process::current() else { return -EFAULT };
    let l = match cur.rlim.get(res) {
        Ok(l) => l,
        Err(e) => return e,
    };
    if rl_write_user(rlim_p, &rl_pack(l)) { 0 } else { -EFAULT }
}

/// `setrlimit(resource, rlim)` (syscall 118): the rules of
/// `RlimitTable::set`; the caller is privileged when its effective uid is 0.
/// The limits are stored and reported, not enforced.
pub fn sys_setrlimit(res: u64, rlim_p: u64) -> i64 {
    let mut b = [0u8; 16];
    if !rl_read_user(rlim_p, &mut b) {
        return -EFAULT;
    }
    let new = rl_unpack(&b);
    let Some(cur) = process::current() else { return -EFAULT };
    let privileged = cur.cred.euid == 0;
    match cur.rlim.set(res, new, privileged) {
        Ok(()) => 0,
        Err(e) => e,
    }
}

/// `prlimit64(pid, resource, new, old)` (syscall 119; `old` rides in r10):
/// read and/or replace one limit in one call.  Only the caller's own limits
/// are reachable (`pid` 0 or its own pid); another process is `-EPERM`.  As on
/// Linux the old value is copied out after the new one is applied.
pub fn sys_prlimit64(pid: u64, res: u64, new_p: u64, old_p: u64) -> i64 {
    if pid != 0 && pid != process::getpid() {
        return -crate::user::rlimit_core::EPERM;
    }
    let new = if new_p != 0 {
        let mut b = [0u8; 16];
        if !rl_read_user(new_p, &mut b) {
            return -EFAULT;
        }
        Some(rl_unpack(&b))
    } else {
        None
    };
    let Some(cur) = process::current() else { return -EFAULT };
    let old = match cur.rlim.get(res) {
        Ok(l) => l,
        Err(e) => return e,
    };
    if let Some(n) = new {
        let privileged = cur.cred.euid == 0;
        if let Err(e) = cur.rlim.set(res, n, privileged) {
            return e;
        }
    }
    if old_p != 0 && !rl_write_user(old_p, &rl_pack(old)) {
        return -EFAULT;
    }
    0
}

/// The page-rounded `[start, end)` of a `mlock` / `munlock` range, or `None`
/// when it wraps or leaves user space.
fn lock_range(addr: u64, len: u64) -> Option<(u64, u64)> {
    let end = addr.checked_add(len)?;
    let start = addr & !(PAGE - 1);
    let end = end.checked_add(PAGE - 1)? & !(PAGE - 1);
    if start < USER_BASE || end > USER_END {
        return None;
    }
    Some((start, end))
}

/// True when every page of `[start, end)` is mapped (a lazy reservation
/// counts too -- its pages fault in on demand, exactly what `mlock` wants
/// to pin).
fn range_mapped(start: u64, end: u64) -> bool {
    let Some(cur) = process::current() else { return false };
    let Some(aspace): Option<&AddressSpace> = cur.aspace.as_ref() else { return false };
    let mut v = start;
    while v < end {
        if aspace.range_free(v, PAGE) && aspace.vm_find(v).is_none() {
            return false;
        }
        v += PAGE;
    }
    true
}

/// `mlock(addr, len)` (syscall 120): pin a range against reclaim (the
/// sweeper skips locked reservations) and fault the anonymous pages of
/// lazy reservations in -- resident, the pages the caller is about to
/// trust stay that way.  `len` 0 is a no-op; `-ENOMEM` when the range is
/// not fully mapped / reserved or (unprivileged) is larger than the soft
/// RLIMIT_MEMLOCK; `-EPERM` for an unprivileged caller whose
/// RLIMIT_MEMLOCK is 0.
pub fn sys_mlock(addr: u64, len: u64) -> i64 {
    if len == 0 {
        return 0;
    }
    let Some((start, end)) = lock_range(addr, len) else { return -ENOMEM };
    let Some(cur) = process::current() else { return -EFAULT };
    if cur.cred.euid != 0 {
        use crate::user::rlimit_core::{RLIMIT_MEMLOCK, RLIM_INFINITY};
        let soft = cur.rlim.get(RLIMIT_MEMLOCK).map_or(RLIM_INFINITY, |l| l.cur);
        if soft == 0 {
            return -crate::user::rlimit_core::EPERM;
        }
        if soft != RLIM_INFINITY && end - start > soft {
            return -ENOMEM;
        }
    }
    if !range_mapped(start, end) {
        return -ENOMEM;
    }
    // Populate the lazy reservations of the range: an absent anonymous page
    // becomes a resident zero page now (not on the first touch), charged to
    // the caller like every other fault-in.
    let Some(aspace) = cur.aspace.as_mut() else { return -EFAULT };
    let mut v = start;
    while v < end {
        if let Some(vm) = aspace.vm_find(v) {
            if vm.kind == crate::mem::vma::VmaKind::Anon {
                if let Some((_, pte)) = aspace.pte_raw(v) {
                    if pte & crate::mem::vmm::pte_flags::P == 0 {
                        let Some(phys) = crate::mem::reclaim::alloc_frame() else {
                            return -ENOMEM;
                        };
                        if !aspace.map_page(v, phys, vm.w, vm.x) {
                            crate::mem::pmm::free_page(phys);
                            return -ENOMEM;
                        }
                        cur.rss_pages += 1;
                        cur.fault_min += 1;
                    }
                }
            }
        }
        v += PAGE;
    }
    aspace.vm_set_locked(start, end, true);
    0
}

/// `munlock(addr, len)` (syscall 121): the same range check, then the pin
/// comes off (reclaim may swap the pages out again).
pub fn sys_munlock(addr: u64, len: u64) -> i64 {
    if len == 0 {
        return 0;
    }
    let Some((start, end)) = lock_range(addr, len) else { return -ENOMEM };
    if range_mapped(start, end) {
        if let Some(cur) = process::current() {
            if let Some(aspace) = cur.aspace.as_ref() {
                aspace.vm_set_locked(start, end, false);
            }
        }
        0
    } else {
        -ENOMEM
    }
}

/// Size in bytes of the CPU mask the kernel speaks: one 64-bit word.  User
/// processes run on a single CPU here, so the only valid mask is CPU 0.
const CPUMASK_BYTES: u64 = 8;

/// `-ESRCH` unless `pid` is 0 (the caller) or a process that exists.
fn sched_target_ok(pid: u64) -> bool {
    pid == 0 || process::with_pid_mut(pid, |_| ()).is_some()
}

/// `sched_getaffinity(pid, len, mask)` (syscall 122): like the Linux raw call,
/// it needs `len` to be a multiple of 8 and at least 8, writes the 8-byte mask
/// (CPU 0 only) and returns the number of bytes written.
pub fn sys_sched_getaffinity(pid: u64, len: u64, mask_p: u64) -> i64 {
    if len < CPUMASK_BYTES || len % 8 != 0 {
        return -EINVAL;
    }
    if !sched_target_ok(pid) {
        return -3; // ESRCH
    }
    if !rl_write_user(mask_p, &1u64.to_le_bytes()) {
        return -EFAULT;
    }
    CPUMASK_BYTES as i64
}

/// `sched_setaffinity(pid, len, mask)` (syscall 123): accepted when the mask
/// contains CPU 0 (the only CPU user processes run on), `-EINVAL` otherwise.
/// Nothing to pin: it changes no scheduling.
pub fn sys_sched_setaffinity(pid: u64, len: u64, mask_p: u64) -> i64 {
    if len == 0 {
        return -EINVAL;
    }
    let mut b = [0u8; 8];
    let n = core::cmp::min(len, CPUMASK_BYTES) as usize;
    if !rl_read_user(mask_p, &mut b[..n]) {
        return -EFAULT;
    }
    if !sched_target_ok(pid) {
        return -3; // ESRCH
    }
    if u64::from_le_bytes(b) & 1 == 0 {
        return -EINVAL;
    }
    0
}

/// `gettimeofday(tv, tz)` (syscall 53): the realtime clock of
/// `clock_gettime(CLOCK_REALTIME)` in `struct timeval` clothes (i64 sec,
/// i64 usec).  `tz` is accepted and ignored, like on Linux.
pub fn sys_gettimeofday(tv_p: u64, _tz_p: u64) -> i64 {
    let ns = realtime_ns();
    let pair = [(ns / 1_000_000_000) as i64, ((ns % 1_000_000_000) / 1000) as i64];
    if tv_p == 0 {
        return 0; // a NULL tv is a plain "what time is it" probe
    }
    let Some(cur) = process::current() else { return -EFAULT };
    let Some(aspace): Option<&AddressSpace> = cur.aspace.as_ref() else { return -EFAULT };
    let mut b = [0u8; 16];
    b[0..8].copy_from_slice(&pair[0].to_le_bytes());
    b[8..16].copy_from_slice(&pair[1].to_le_bytes());
    if !aspace.ensure_writable(tv_p) || !aspace.write(tv_p, &b, false) {
        return -EFAULT;
    }
    0
}

/// `sleep(ms)` (syscall 5), what mlibc's sleep() is built on.  One park is
/// bounded (`MAX_SLEEP_MS`), the call is not: it parks again until the time is
/// up.  A signal that is going to act ends it early, still with 0 -- this call
/// has no way to report the time left (nanosleep does).
pub fn sys_sleep(ms: u64) -> i64 {
    if ms == 0 {
        process::yield_current();
        return 0;
    }
    let deadline = crate::arch::clock::now_ns().saturating_add(ms.saturating_mul(1_000_000));
    loop {
        let now = crate::arch::clock::now_ns();
        if now >= deadline || crate::user::signal::sleep_should_end() {
            return 0;
        }
        process::sleep_current_ns(deadline - now);
    }
}

/// `nanosleep(req, rem)` (syscall 54): sleep until the requested span has
/// elapsed on the system clock.  Phase 3.5.1 made it honest on both counts
/// it used to fudge: the span is nanoseconds (the wake-up is a clock
/// deadline the one-shot timer arms itself for, see hw/apic.rs -- the old
/// version rounded to the 10 ms tick and added one), and it is not "house
/// capped" any more: one park is bounded (`MAX_SLEEP_MS`) but the call
/// loops until the deadline, so `sleep 60` sleeps 60 s.
///
/// A sleep is cut short by a signal that is going to act -- a handler to run
/// or a default action that ends the process (`signal::sleep_should_end`):
/// the call then answers -EINTR with the time left in `rem`.  Anything else
/// that wakes the process early (an ignored signal, a futex wake) just goes
/// back to sleep.  `rem` is zeroed on a complete sleep.
pub fn sys_nanosleep(req_p: u64, rem_p: u64) -> i64 {
    let read_i64 = |p: u64, out: &mut i64| -> bool {
        let Some(cur) = process::current() else { return false };
        let Some(aspace): Option<&AddressSpace> = cur.aspace.as_ref() else { return false };
        let mut b = [0u8; 8];
        if !aspace.read(p, &mut b) {
            return false;
        }
        *out = i64::from_le_bytes(b);
        true
    };
    let write_rem = |ns: u64| -> bool {
        if rem_p == 0 {
            return true;
        }
        let Some(cur) = process::current() else { return false };
        let Some(aspace): Option<&AddressSpace> = cur.aspace.as_ref() else { return false };
        let mut b = [0u8; 16];
        b[0..8].copy_from_slice(&((ns / 1_000_000_000) as i64).to_le_bytes());
        b[8..16].copy_from_slice(&((ns % 1_000_000_000) as i64).to_le_bytes());
        aspace.ensure_writable(rem_p) && aspace.write(rem_p, &b, false)
    };
    let (mut sec, mut nsec) = (0i64, 0i64);
    if !read_i64(req_p, &mut sec) || !read_i64(req_p + 8, &mut nsec) {
        return -EFAULT;
    }
    if nsec < 0 || nsec >= 1_000_000_000 || sec < 0 {
        return -EINVAL;
    }
    let ns = (sec as u64).saturating_mul(1_000_000_000).saturating_add(nsec as u64);
    if ns == 0 {
        process::yield_current();
        return if write_rem(0) { 0 } else { -EFAULT };
    }
    let deadline = crate::arch::clock::now_ns().saturating_add(ns);
    loop {
        let now = crate::arch::clock::now_ns();
        if now >= deadline {
            break;
        }
        if crate::user::signal::sleep_should_end() {
            return if write_rem(deadline - now) { -EINTR } else { -EFAULT };
        }
        process::sleep_current_ns(deadline - now);
    }
    if write_rem(0) {
        0
    } else {
        -EFAULT
    }
}

/// `sethostname(name, len)` (syscall 69): the node name `uname` reports.
/// No permission check yet (there is only root); at most 64 bytes, UTF-8,
/// no NUL or newline.
pub fn sys_sethostname(name_p: u64, len: u64) -> i64 {
    if len == 0 || len > 64 {
        return -EINVAL;
    }
    let mut buf = [0u8; 64];
    let Some(cur) = process::current() else { return -EFAULT };
    let Some(aspace): Option<&AddressSpace> = cur.aspace.as_ref() else { return -EFAULT };
    if !aspace.read(name_p, &mut buf[..len as usize]) {
        return -EFAULT;
    }
    match core::str::from_utf8(&buf[..len as usize]) {
        Ok(s) if crate::lib::uts::set_nodename(s) => 0,
        _ => -EINVAL,
    }
}

/// `sync()` (syscall 103): push every mounted file system's dirty state to
/// its device -- the same flush `reboot` ends with.  Always succeeds (the
/// failures are logged by `sync_all`, like POSIX: sync() has no error).
pub fn sys_sync() -> i64 {
    crate::fs::fsys::sync_all();
    0
}

/// `reboot(cmd)` (syscall 57): flush every file system, then restart or
/// power the machine off.  The commands are the Linux ones; anything else
/// is -EINVAL.  How the machine actually restarts or powers off is the
/// port's (arch/<arch>/power.rs).
pub fn sys_reboot(cmd: u64) -> i64 {
    const LINUX_REBOOT_CMD_RESTART: u64 = 0x0123_4567;
    const LINUX_REBOOT_CMD_POWER_OFF: u64 = 0x4321_FEDC;
    const LINUX_REBOOT_CMD_HALT: u64 = 0xCDEF_0123;
    match cmd {
        LINUX_REBOOT_CMD_RESTART | LINUX_REBOOT_CMD_POWER_OFF => {
            crate::fs::fsys::sync_all();
            if cmd == LINUX_REBOOT_CMD_POWER_OFF {
                power_off()
            } else {
                // The chipset / emulator reset routes; spins with
                // interrupts off if nothing answers.
                crate::arch::power::restart_chipset()
            }
        }
        LINUX_REBOOT_CMD_HALT => {
            crate::fs::fsys::sync_all();
            crate::arch::irq::park()
        }
        _ => -EINVAL,
    }
}

/// Power the machine off (the port knows how: arch/<arch>/power.rs).
fn power_off() -> ! {
    crate::arch::power::power_off()
}

// --------------------------------------------------- sessions (phase 3.3.4)

/// `setsid()` (syscall 59): a new session and a new process group, both
/// led by the caller -- the classic getty/shell move before claiming a
/// controlling terminal (TIOCSCTTY).  Refused with -EPERM when the caller
/// is already a process group leader (its pid already names a group:
/// POSIX's guard against two sessions sharing a number).
pub fn sys_setsid() -> i64 {
    const EPERM: i64 = 1;
    let Some(cur) = process::current() else { return -EFAULT };
    // The session is the *process's* (phase 4.2): the group id names it,
    // and the sibling threads follow.
    let tg = cur.tgid;
    if cur.pgid == tg {
        return -EPERM;
    }
    cur.sid = tg;
    cur.pgid = tg;
    cur.ctty = 0; // a new session has no controlling terminal yet
    process::for_siblings(|q| {
        q.sid = tg;
        q.pgid = tg;
        q.ctty = 0;
    });
    tg as i64
}

/// `setpgid(pid, pgid)` (syscall 60): move `pid` (0 = the caller) into
/// `pgid` (0 = the target's own pid, the "make it a leader" spelling).
/// The rules that matter here: the target exists (-ESRCH), the group is
/// positive (-EINVAL), an existing group may only be joined inside the
/// target's own session (-EPERM), a session leader never moves (-EPERM),
/// and only the caller or a forked child still on its pre-exec legs may
/// move (-EPERM, the POSIX `EACCES` case folds into it: a post-exec child
/// cannot be regrouped).
pub fn sys_setpgid(pid: u64, pgid: u64) -> i64 {
    const ESRCH: i64 = 3;
    const EINVAL: i64 = 22;
    const EPERM: i64 = 1;
    let Some(cur) = process::current() else { return -EFAULT };
    let me = cur.tgid; // the process, whichever thread asks (phase 4.2)
    let target = if pid == 0 { me } else { pid };
    if pgid > i32::MAX as u64 {
        return -EINVAL;
    }
    let group = if pgid == 0 { target } else { pgid };
    if group == 0 {
        return -EINVAL;
    }
    // The target's row (it may be us -- with_pid_mut walks the table, and
    // for the caller it finds CURRENT just as well).
    let Some((sid, ppid)) =
        process::with_pid_mut(target, |p| (p.sid, p.ppid))
    else {
        return -ESRCH;
    };
    // A session leader is pinned into its group (POSIX).
    if sid == target {
        return -EPERM;
    }
    // Only self or a direct, still-malleable child.
    if target != me && ppid != me {
        return -EPERM;
    }
    // Joining an existing group stays inside the session.
    if group != target && !process::group_exists_in_session(group, sid) {
        return -EPERM;
    }
    let _ = process::with_pid_mut(target, |p| p.pgid = group);
    if target == me {
        // The caller's own process: every thread of it changes group.
        if let Some(cur) = process::current() {
            cur.pgid = group;
        }
        process::for_siblings(|q| q.pgid = group);
    }
    0
}

/// `getpgid(pid)` (syscall 61): the process group of `pid` (0 = the
/// caller -- which is how mlibc's `getpgrp` spells itself).  -ESRCH when
/// there is no such live process.
pub fn sys_getpgid(pid: u64) -> i64 {
    const ESRCH: i64 = 3;
    let me = process::tgid();
    let target = if pid == 0 { me } else { pid };
    process::with_pid_mut(target, |p| p.pgid).map_or(-ESRCH, |g| g as i64)
}

/// `getsid(pid)` (syscall 146): the session of `pid` (0 = the caller) --
/// what xterm records in ut_session, and a getty / daemon query.  -ESRCH
/// when there is no such live process.
pub fn sys_getsid(pid: u64) -> i64 {
    const ESRCH: i64 = 3;
    let me = process::tgid();
    let target = if pid == 0 { me } else { pid };
    process::with_pid_mut(target, |p| p.sid).map_or(-ESRCH, |s| s as i64)
}
