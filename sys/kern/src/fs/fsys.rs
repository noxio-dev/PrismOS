// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Kernel side of the file system stack (phase 1.4): the global VFS instance,
// the current directory, disk / GPT partition discovery, mounting and the
// wall clock feeding the inode timestamps.  The VFS and ext4 code themselves
// (vfs.rs, ext4/) know nothing about the kernel.
//
// The boot-time log lines are rc(8)-flavoured ("Mounting /: ...",
// "WARNING:" for the failures), matching main.rs.

use crate::boot::BootInfo;
use crate::hw::blk::{BlkError, read_gpt, BlockDev, GptEntry, Partition};
use crate::hw::disk::{self, Disk};
use crate::fs::devfs::DevFs;
use crate::fs::ext4::Ext4;
use crate::fs::procfs::ProcFs;
use crate::fs::sysfs::SysFs;
use crate::fs::tmpfs::{TmpFs, MAX_BYTES, MAX_FILES};
use crate::fs::vfs::{self, FsError, Vfs};
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// Interior-mutable global for state only touched from the (single) shell
/// context: no IRQ handler and no second CPU ever looks at it.
struct Global<T>(UnsafeCell<T>);
// SAFETY: see above -- there is no concurrent access.
unsafe impl<T> Sync for Global<T> {}

static VFS: Global<Vfs> = Global(UnsafeCell::new(Vfs::new()));
static CWD: Global<String> = Global(UnsafeCell::new(String::new()));

pub fn vfs() -> &'static mut Vfs {
    // SAFETY: single-context access, see `Global`.
    unsafe { &mut *VFS.0.get() }
}

pub fn cwd() -> &'static str {
    // SAFETY: as above.
    let s = unsafe { &*CWD.0.get() };
    if s.is_empty() {
        "/"
    } else {
        s.as_str()
    }
}

pub fn set_cwd(p: &str) {
    // SAFETY: as above.
    unsafe { *CWD.0.get() = String::from(p) };
}

/// Absolute, normalized form of a user supplied path.
pub fn abs(path: &str) -> String {
    vfs::normalize(cwd(), path)
}

// ------------------------------------------------------------------- clock

/// Days since 1970-01-01 of a proleptic Gregorian date.
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Inverse of `days_from_civil`.
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Seconds since the Unix epoch from the RTC (0 when it cannot be read).
pub fn unix_now() -> u32 {
    match crate::arch::rtc::read() {
        Some(t) => {
            let days = days_from_civil(t.year as i64, t.month as i64, t.day as i64);
            let secs = days * 86400 + t.hour as i64 * 3600 + t.min as i64 * 60 + t.sec as i64;
            secs.clamp(0, u32::MAX as i64) as u32
        }
        None => 0,
    }
}

/// The time written to inodes: CLOCK_REALTIME once it runs, so that files
/// follow `clock_settime`; the RTC itself before that.
fn file_time() -> u32 {
    match crate::user::sysc::realtime_started() {
        Some(ns) => (ns / 1_000_000_000).min(u32::MAX as u64) as u32,
        None => unix_now(),
    }
}

/// "YYYY-MM-DD HH:MM" for a Unix timestamp.
pub struct Stamp(pub u32);

impl core::fmt::Display for Stamp {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let t = self.0 as i64;
        let (y, m, d) = civil_from_days(t.div_euclid(86400));
        let s = t.rem_euclid(86400);
        write!(f, "{:04}-{:02}-{:02} {:02}:{:02}", y, m, d, s / 3600, (s % 3600) / 60)
    }
}

// ------------------------------------------------------------- memory root

/// The live ISO's root filesystem: an ext4 image the loader loaded into RAM
/// as a module (`rootfs_load="YES"` in the ISO's loader.conf).  The module
/// sits in identity-mapped memory below 4 GiB; writes land in RAM.
struct MemDev {
    phys: u64,
    sectors: u64,
}

impl MemDev {
    fn at(&self, lba: u64, len: usize) -> Result<*mut u8, BlkError> {
        let end = lba.checked_add((len / 512) as u64).ok_or(BlkError::OutOfRange)?;
        if end > self.sectors {
            return Err(BlkError::OutOfRange);
        }
        let p = crate::mem::vmm::phys_access(self.phys + lba * 512).ok_or(BlkError::Io)?;
        Ok(p as *mut u8)
    }
}

impl BlockDev for MemDev {
    fn sectors(&self) -> u64 {
        self.sectors
    }

    fn read(&self, lba: u64, buf: &mut [u8]) -> Result<(), BlkError> {
        let p = self.at(lba, buf.len())?;
        // SAFETY: bounds checked, both ranges are in mapped RAM.
        unsafe { core::ptr::copy_nonoverlapping(p, buf.as_mut_ptr(), buf.len()) };
        Ok(())
    }

    fn write(&self, lba: u64, buf: &[u8]) -> Result<(), BlkError> {
        let p = self.at(lba, buf.len())?;
        // SAFETY: as above.
        unsafe { core::ptr::copy_nonoverlapping(buf.as_ptr(), p, buf.len()) };
        Ok(())
    }

    fn flush(&self) -> Result<(), BlkError> {
        Ok(())
    }
}

fn module_field_is(field: &[u8], want: &[u8]) -> bool {
    let n = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    &field[..n] == want
}

fn rootfs_module(bi: &BootInfo) -> Option<&crate::boot::Module> {
    bi.modules()
        .iter()
        .find(|m| module_field_is(&m.kind, b"rootfs") || module_field_is(&m.name, b"rootfs"))
}

/// Mount the rootfs module when the loader provided one; returns true on
/// success.
fn try_mem_root(bi: Option<&BootInfo>) -> bool {
    let Some(bi) = bi else { return false };
    let Some(m) = rootfs_module(bi) else { return false };
    let sectors = m.size / 512;
    if sectors == 0 {
        crate::kprintln!("WARNING: rootfs module is empty");
        return false;
    }
    match Ext4::mount(Box::new(MemDev { phys: m.phys, sectors })) {
        Ok(fs) => match vfs().mount("/", Box::new(fs)) {
            Ok(()) => {
                let st = vfs().statfs("/").unwrap_or_default();
                crate::kprintln!(
                    "Mounting /: rootfs module (ext4 in RAM, {} MiB, {} MiB free, read-write).",
                    (st.blocks * st.block_size as u64) >> 20,
                    (st.free_blocks * st.block_size as u64) >> 20
                );
                crate::fs::procfs::set_root_source("rootfs (memory)");
                true
            }
            Err(e) => {
                crate::kprintln!("WARNING: cannot mount rootfs module on /: {}", e.as_str());
                false
            }
        },
        Err(e) => {
            crate::kprintln!("WARNING: rootfs module is not a mountable ext4 image: {}", e.as_str());
            false
        }
    }
}

// ------------------------------------------------------- device discovery

/// An ext2/3/4 volume found on a disk (SATA, NVMe or USB).
#[derive(Clone, Copy)]
pub struct Found {
    pub disk: usize,
    /// GPT partition number (1-based), `None` for the whole disk.
    pub part: Option<usize>,
    pub first: u64,
    pub sectors: u64,
}

fn gpt_of(d: &Disk) -> ([GptEntry; 16], usize) {
    let mut e = [GptEntry { type_guid: [0; 16], first: 0, last: 0 }; 16];
    let n = read_gpt(d, &mut e);
    (e, n)
}

/// Every ext volume on every disk (whole-disk file systems first, then GPT
/// partitions in table order).
pub fn scan() -> Vec<Found> {
    let mut out = Vec::new();
    for i in 0..disk::count() {
        let Some(d) = disk::get(i) else { continue };
        if Ext4::probe(&d) {
            out.push(Found { disk: i, part: None, first: 0, sectors: d.sectors() });
            continue;
        }
        let (ents, n) = gpt_of(&d);
        for (k, e) in ents[..n].iter().enumerate() {
            let len = e.last - e.first + 1;
            let p = Partition { dev: d, start: e.first, len };
            if Ext4::probe(&p) {
                out.push(Found { disk: i, part: Some(k + 1), first: e.first, sectors: len });
            }
        }
    }
    out
}

fn open_dev(f: &Found) -> Option<Box<dyn BlockDev>> {
    let d = disk::get(f.disk)?;
    Some(match f.part {
        None => Box::new(d),
        Some(_) => Box::new(Partition { dev: d, start: f.first, len: f.sectors }),
    })
}

/// Find a volume by "disk", "diskN", "disk:part" or "diskN:part"
/// (partition numbers start at 1).
pub fn find(spec: &str) -> Option<Found> {
    // The optional "disk" prefix matches the names shown by `mount -l` and
    // the boot log ("disk 0 partition 3").
    let spec = spec.strip_prefix("disk").unwrap_or(spec);
    let (d, p) = match spec.split_once(':') {
        Some((d, p)) => (d.parse::<usize>().ok()?, Some(p.parse::<usize>().ok()?)),
        None => (spec.parse::<usize>().ok()?, None),
    };
    let all = scan();
    all.iter().copied().find(|f| f.disk == d && (p.is_none() || f.part == p))
}

// ---------------------------------------------------------------- mounting

pub fn mount(f: &Found, path: &str, read_only: bool) -> Result<(), FsError> {
    let dev = open_dev(f).ok_or(FsError::Io)?;
    let fs = if read_only { Ext4::mount_ro(dev)? } else { Ext4::mount(dev)? };
    if !fs.why_read_only().is_empty() {
        crate::kprintln!("WARNING: {} is mounted read-only: {}.", path, fs.why_read_only());
    }
    vfs().mount(path, Box::new(fs))
}

/// Disk that holds "/" (usize::MAX: none, or a root in memory).
static ROOT_DISK: AtomicUsize = AtomicUsize::new(usize::MAX);

pub fn root_disk() -> Option<usize> {
    Some(ROOT_DISK.load(Ordering::Relaxed)).filter(|&d| d != usize::MAX)
}

/// The volume PrismOS lives on.  The loader names the one it read the kernel
/// from: that one or none, never another system's root.  Without a name (the
/// kernel came from a FAT volume, arm64) it is the first one that holds the
/// loader's files, which a foreign root does not have.
fn pick_root(bi: Option<&BootInfo>, found: &[Found]) -> Option<Found> {
    match bi.and_then(|b| b.root()) {
        Some(r) => find_uuid(r, found),
        None => find_system(found),
    }
}

/// The volume with the loader's UUID.  A disk and its copy share it: the one
/// that also starts at the same sector comes first.
fn find_uuid(r: &crate::boot::Root, found: &[Found]) -> Option<Found> {
    let same = |f: &&Found| open_dev(f).and_then(|d| Ext4::uuid(&*d)) == Some(r.uuid);
    let hits: Vec<Found> = found.iter().filter(same).copied().collect();
    hits.iter().find(|f| f.first == r.lba).or(hits.first()).copied()
}

/// The first volume of `found` that holds a PrismOS boot tree.  Each one is
/// probed read-only: no journal replay, nothing written to a foreign disk.
fn find_system(found: &[Found]) -> Option<Found> {
    for f in found {
        let Some(dev) = open_dev(f) else { continue };
        let Ok(fs) = Ext4::mount_ro(dev) else { continue };
        if vfs().mount("/", Box::new(fs)).is_err() {
            continue;
        }
        let ours = vfs().exists("/boot/loader.conf") || vfs().exists("/boot/kernel/kernel");
        let _ = vfs().umount("/");
        if ours {
            return Some(*f);
        }
    }
    None
}

/// "0a1b2c3d-..." for a volume's UUID.
struct Uuid<'a>(&'a [u8; 16]);

impl core::fmt::Display for Uuid<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        for (i, b) in self.0.iter().enumerate() {
            let dash = if matches!(i, 4 | 6 | 8 | 10) { "-" } else { "" };
            write!(f, "{}{:02x}", dash, b)?;
        }
        Ok(())
    }
}

/// Can `init` already find the system, on the disks registered so far or in
/// the loader's rootfs module?  Boot context, before `init`.
#[cfg(target_arch = "x86_64")]
pub fn system_present(bi: &BootInfo) -> bool {
    rootfs_module(bi).is_some() || pick_root(Some(bi), &scan()).is_some()
}

/// Frames below this many free pages are never handed to a tmpfs: the
/// kernel (page tables, stacks) must keep a margin to breathe.
const TMPFS_PAGE_MARGIN: usize = 256;

fn tmp_page_alloc() -> Option<u64> {
    // Short of RAM: programs' idle pages go to swap before a write fails with
    // ENOSPC.
    let room = || crate::mem::pmm::free_pages_for(TMPFS_PAGE_MARGIN as u64) >= TMPFS_PAGE_MARGIN as u64;
    while !room() {
        if crate::mem::reclaim::sweep_hard(TMPFS_PAGE_MARGIN) == 0 {
            return None;
        }
    }
    crate::mem::pmm::alloc_page()
}

fn tmp_page_free(phys: u64) {
    // The file stops owning the frame: free it unless a mapping still holds
    // it (then the last unmap frees it, through the same release).
    if crate::mem::cow::release(phys) {
        crate::mem::pmm::free_page(phys);
    }
}

fn tmp_page_ptr(phys: u64) -> *mut u8 {
    crate::mem::vmm::phys_access(phys).unwrap_or_else(|| crate::mem::vmm::phys_to_virt(phys)) as *mut u8
}

/// Size of the POSIX shared memory tmpfs on /dev/shm (phase 2.2).
const SHM_BYTES: u64 = 32 * 1024 * 1024;
const SHM_FILES: u64 = 1024;

/// Boot-time setup: install the clock, mount the system's volume on "/"
/// and the device directory on /dev (phase 2.6).
pub fn init(bi: Option<&BootInfo>) {
    vfs::set_clock(file_time);
    // tmpfs file data lives in PMM frames (phase 2.2 for Xorg): that is what
    // lets a file page be mapped MAP_SHARED.  The file owns its frames
    // through the same refcount table fork and DRM use, so a frame a mapping
    // still holds outlives the file.
    vfs::set_page_ops(vfs::PageOps { alloc: tmp_page_alloc, free: tmp_page_free, ptr: tmp_page_ptr });
    let mem_root = try_mem_root(bi);
    if !mem_root {
        let found = scan();
        let Some(f) = pick_root(bi, &found) else {
            match bi.and_then(|b| b.root()) {
                Some(r) => crate::kprintln!(
                    "WARNING: the volume the kernel was loaded from (UUID {}) is on no disk the kernel can see; nothing mounted",
                    Uuid(&r.uuid)
                ),
                None => crate::kprintln!("WARNING: no volume holds PrismOS, nothing mounted"),
            }
            return;
        };
        let f = &f;
        let name = |f: &Found| -> String {
            match f.part {
                None => alloc::format!("disk {}", f.disk),
                Some(p) => alloc::format!("disk {} partition {}", f.disk, p),
            }
        };
        match mount(f, "/", false) {
            Ok(()) => {
                ROOT_DISK.store(f.disk, Ordering::Relaxed);
                let m = vfs().mounts();
                let st = vfs().statfs("/").unwrap_or_default();
                crate::kprintln!(
                    "Mounting /: {} ({}, {} MiB, {} MiB free, {}).",
                    name(f),
                    m.first().map_or("?", |m| m.fs_name),
                    (st.blocks * st.block_size as u64) >> 20,
                    (st.free_blocks * st.block_size as u64) >> 20,
                    if m.first().map_or(true, |m| m.read_only) { "read-only" } else { "read-write" }
                );
                // What /proc/mounts calls the root (the volume's boot-time name).
                crate::fs::procfs::set_root_source(&name(f));
            }
            Err(e) => crate::kprintln!("WARNING: {} is not mountable: {}", name(f), e.as_str()),
        }
    }
    // /dev holds the device nodes (console, tty, null, zero, full) served
    // by the descriptor layer (user/fd.rs).  It needs an existing /dev
    // directory in the root file system (the build creates one); without a
    // root mount there is nothing to hang it on either.
    if vfs().is_mounted() {
        match vfs().mount("/dev", Box::new(DevFs::new())) {
            Ok(()) => {
                crate::kprintln!("Mounting devfs on /dev (console, tty, tty0, ttyS0, null, zero, full).");
                // /dev/shm: the POSIX shared memory tmpfs (shm_open,
                // memfd_create).  Its mount point is a directory devfs
                // itself provides, so nothing on the root disk is needed.
                match vfs().mount("/dev/shm", Box::new(TmpFs::with_limits(SHM_BYTES, SHM_FILES))) {
                    Ok(()) => crate::kprintln!(
                        "Mounting tmpfs on /dev/shm (RAM, {} MiB / {} files quota).",
                        SHM_BYTES >> 20,
                        SHM_FILES
                    ),
                    Err(e) => crate::kprintln!("WARNING: cannot mount tmpfs on /dev/shm: {}", e.as_str()),
                }
            }
            Err(e) => crate::kprintln!("WARNING: cannot mount devfs on /dev: {}", e.as_str()),
        }
    }
    // What the kernel does NOT mount anymore (phase 3.3.7): /tmp and
    // /proc are pid 1's to set up -- init mounts them through
    // `mount(2)` like on a real unix (the kernel keeps / and /dev, the
    // devtmpfs split).  The rescue shell asks for the same two through
    // `mount_proc_and_tmp` below, because with init gone there is nobody
    // else to do it.
}

/// The rescue mode's mounts (phase 3.3.7): the kernel shell has no init
/// above it, so the kernel hands it the /tmp and /proc a session would
/// have mounted -- same file systems, same log lines as init's boot.
pub fn mount_proc_and_tmp() {
    if !vfs().is_mounted() {
        return;
    }
    // Idempotent: a second call (a rescue hand-over after a session, a
    // restart) leaves the working mounts alone.
    let mounted = |p: &str| vfs().mounts().iter().any(|m| m.path == p);
    // /tmp is a tmpfs (phase 3.3): RAM-backed, everything the VFS can do
    // to a file system, bounded by a 16 MiB / 4096-file quota (fs/tmpfs.rs).
    // The mount needs an existing /tmp directory in the root -- the build
    // creates one (1777); mkdir_p keeps older images working.
    if !mounted("/tmp") {
        match vfs().mkdir_p("/tmp", 0o1777) {
            Ok(()) => match vfs().mount("/tmp", Box::new(TmpFs::new())) {
                Ok(()) => crate::kprintln!(
                    "Mounting tmpfs on /tmp (RAM, {} MiB / {} files quota).",
                    MAX_BYTES >> 20,
                    MAX_FILES
                ),
                Err(e) => crate::kprintln!("WARNING: cannot mount tmpfs on /tmp: {}", e.as_str()),
            },
            Err(e) => crate::kprintln!("WARNING: cannot create /tmp: {}", e.as_str()),
        }
    }
    // /proc is the generated kernel / process state (phase 3.3,
    // fs/procfs.rs): version, uptime, meminfo, cpuinfo, cmdline, mounts,
    // self and one directory per live process.  Read-only by construction.
    if !mounted("/proc") {
        match vfs().mkdir_p("/proc", 0o555) {
            Ok(()) => match vfs().mount("/proc", Box::new(ProcFs::new())) {
                Ok(()) => crate::kprintln!("Mounting procfs on /proc (generated, read-only)."),
                Err(e) => crate::kprintln!("WARNING: cannot mount procfs on /proc: {}", e.as_str()),
            },
            Err(e) => crate::kprintln!("WARNING: cannot create /proc: {}", e.as_str()),
        }
    }
    // /sys: the device tree libdrm / X look the DRM card and the input
    // devices up in (fs/sysfs.rs).  Read-only, built from what the boot found.
    if !mounted("/sys") {
        match vfs().mkdir_p("/sys", 0o555) {
            Ok(()) => match vfs().mount("/sys", Box::new(SysFs::new())) {
                Ok(()) => crate::kprintln!("Mounting sysfs on /sys (read-only)."),
                Err(e) => crate::kprintln!("WARNING: cannot mount sysfs on /sys: {}", e.as_str()),
            },
            Err(e) => crate::kprintln!("WARNING: cannot create /sys: {}", e.as_str()),
        }
    }
}

// ------------------------------------------------ mount / umount (phase 3.3)

/// `mount(source, target, fstype, flags)` (syscall 55): mount a discovered
/// ext volume ("disk1", "disk0:2" -- the names the boot log and `mount -l`
/// print) or a fresh tmpfs at an existing directory.  Read-only is the
/// only flag; `fstype` is checked against what the source turns out to be
/// (accepting ext2/3/4 for the ext family).  The kernel's own mounts --
/// /, /dev, /tmp, /proc -- are made the same way at boot.
pub fn sys_mount(src_p: u64, tgt_p: u64, type_p: u64, flags: u64) -> i64 {
    let (src, tgt, fstype) = match (user_str(src_p), user_str(tgt_p), user_str(type_p)) {
        (Ok(s), Ok(t), Ok(y)) => (s, t, y),
        (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => return e,
    };
    let read_only = flags & 1 != 0; // MS_RDONLY
    if read_only && src.is_empty() {
        return -22; // EINVAL
    }
    if fstype == "tmpfs" {
        return vfs().mkdir_p(&tgt, 0o1777).and_then(|_| vfs().mount(&tgt, Box::new(TmpFs::new()))).map_or_else(
            |e| -crate::user::fd::fs_errno(e),
            |_| 0,
        );
    }
    // The process state file system, read-only and generated on read --
    // what init mounts on /proc (phase 3.3.7; the fstype name is the one
    // the mount table's fs_name column shows).
    if fstype == "procfs" {
        return vfs().mkdir_p(&tgt, 0o555).and_then(|_| vfs().mount(&tgt, Box::new(ProcFs::new()))).map_or_else(
            |e| -crate::user::fd::fs_errno(e),
            |_| 0,
        );
    }
    // The device tree (init mounts it on /sys).
    if fstype == "sysfs" {
        return vfs().mkdir_p(&tgt, 0o555).and_then(|_| vfs().mount(&tgt, Box::new(SysFs::new()))).map_or_else(
            |e| -crate::user::fd::fs_errno(e),
            |_| 0,
        );
    }
    // A real volume: resolve the source spec through the discovery scan.
    let Some(f) = find(&src) else {
        return -2; // ENOENT
    };
    if !matches!(fstype.as_str(), "ext2" | "ext3" | "ext4" | "") {
        return -22; // EINVAL
    }
    mount(&f, &tgt, read_only).map_or_else(|e| -crate::user::fd::fs_errno(e), |_| 0)
}

/// `umount(target)` (syscall 56): flush and detach the file system at
/// `target` -- the VFS refuses a busy one (open files, mounts below).
pub fn sys_umount(tgt_p: u64) -> i64 {
    let tgt = match user_str(tgt_p) {
        Ok(t) => t,
        Err(e) => return e,
    };
    vfs().umount(&tgt).map_or_else(|e| -crate::user::fd::fs_errno(e), |_| 0)
}

/// Read a NUL-terminated string from the caller (the mount pair's paths).
fn user_str(ptr: u64) -> Result<String, i64> {
    let Some(cur) = crate::user::process::current() else { return Err(-14) };
    let Some(aspace) = cur.aspace.as_ref() else { return Err(-14) };
    match crate::user::syscall::read_user_cstr(aspace, ptr, 255) {
        Ok(v) => match String::from_utf8(v) {
            Ok(s) => Ok(s),
            Err(_) => Err(-22), // a non-utf8 string is not a path
        },
        Err(e) => Err(e),
    }
}

/// Longest a program's file write waits for its commit (Linux: 5 s).
const COMMIT_MS: u64 = 1000;
/// When the oldest write not committed yet was made (ms, 0 = none).
static PENDING_SINCE: AtomicU64 = AtomicU64::new(0);

/// A program's file write: committed by `background_commit` at the latest.
pub fn write_behind(slot: usize, data: &[u8]) -> vfs::FsResult<usize> {
    let r = vfs().write_behind(slot, data);
    if PENDING_SINCE.load(Ordering::Relaxed) == 0 {
        PENDING_SINCE.store(crate::hw::tick::uptime_ms().max(1), Ordering::Relaxed);
    }
    r
}

/// `write_behind` at an offset of its own (pwrite).
pub fn pwrite_behind(slot: usize, off: u64, data: &[u8]) -> vfs::FsResult<usize> {
    let r = vfs().pwrite_behind(slot, off, data);
    if PENDING_SINCE.load(Ordering::Relaxed) == 0 {
        PENDING_SINCE.store(crate::hw::tick::uptime_ms().max(1), Ordering::Relaxed);
    }
    r
}

/// Commit the pending file writes once they are `COMMIT_MS` old.  Called by
/// the scheduler, interrupts masked: from its idle loop, and by the tick when
/// it interrupts user code -- no file system operation is under way in either.
pub fn background_commit() {
    let since = PENDING_SINCE.load(Ordering::Relaxed);
    if since == 0 {
        return;
    }
    let age = crate::hw::tick::uptime_ms().saturating_sub(since);
    if age < COMMIT_MS {
        // The machine may go idle without a tick: be woken for it.
        crate::arch::irq::arm_timer_at(crate::arch::clock::now_ns() + (COMMIT_MS - age) * 1_000_000);
        return;
    }
    crate::lib::stall::begin();
    commit_now();
    crate::lib::stall::end(crate::lib::stall::COMMIT);
}

/// Commit the pending file writes, if any.
pub fn commit_now() {
    if PENDING_SINCE.swap(0, Ordering::Relaxed) == 0 {
        return;
    }
    if let Err(e) = vfs().commit_pending() {
        crate::kprintln!("WARNING: file system commit failed: {}", e.as_str());
    }
}

/// Flush every mounted file system (used before reboot / halt).
pub fn sync_all() {
    if vfs().is_mounted() {
        if let Err(e) = vfs().sync_all() {
            crate::kprintln!("WARNING: sync failed: {}", e.as_str());
        }
    }
}
