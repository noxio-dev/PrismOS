// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// procfs (phase 3.3): the process / kernel state file system, mounted on
// /proc at boot.  Unlike every other file system here it is *generated*:
// nothing is stored, every read / stat / readdir answers a snapshot of the
// moment -- the seq_file idea.  The one concession to the trait: `read`
// regenerates the whole (small) content and serves the requested slice,
// so a read is O(content) -- these files are a few hundred bytes.
//
// The tree:
//
//   /proc/version   the kernel, its version, its machine
//   /proc/uptime    seconds since boot (two columns, the Linux shape)
//   /proc/meminfo   the PMM's pages, MemTotal / MemFree style
//   /proc/stat      aggregate CPU ticks (user / nice / system / idle)
//   /proc/loadavg   runnable / total process counts (the load columns)
//   /proc/cpuinfo   the CPU the boot probe found
//   /proc/cmdline   the command line the loader handed the kernel
//   /proc/modules   the loaded kernel modules (`lsmod`)
//   /proc/interrupts  the messages of PCI devices (hw/msi.rs)
//   /proc/kmsg      the kernel log, all of it at each read (`dmesg`)
//   /proc/mounts    the mount table (what `df` and `mount` read)
//   /proc/self      -> <pid of the caller> (a symlink)
//   /proc/<pid>/    one directory per live process:
//     cmdline        argv, NUL separated, exactly as execve received it
//     stat           the classic pseudo-numeric line (ps parses it)
//     status         the human-readable one
//     maps           the memory map in the Linux format
//     exe            -> the binary path (a symlink)
//
// Pids appear and vanish with the process table; readdir snapshots it,
// and a lookup of a dead pid is NotFound.  Everything is read-only: the
// file system OF the kernel, not a file system TO it.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::fs::vfs::{self, DirEntry, FileSystem, FileType, FsError, FsResult, Stat, StatFs};
use crate::user::process;

// ------------------------------------------------------------------ layout

/// Inode of the /proc directory itself.
const ROOT: u64 = 1;
/// The static files, in readdir order (self is the magic symlink).
const VERSION: u64 = 2;
const UPTIME: u64 = 3;
const MEMINFO: u64 = 4;
const CPUINFO: u64 = 5;
const CMDLINE: u64 = 6;
const MOUNTS: u64 = 7;
const SELF: u64 = 8;
const PCI: u64 = 9;
const ROUTE: u64 = 10;
const RESOLV: u64 = 11;
const STAT: u64 = 12;
const LOADAVG: u64 = 13;
const IF_INET6: u64 = 14;
const IPV6_ROUTE: u64 = 15;
const NEIGH: u64 = 16;
/// The stall profiler (lib/stall.rs).
const STALLS: u64 = 17;
const MODULES: u64 = 18;
const KMSG: u64 = 19;
const INTERRUPTS: u64 = 20;

/// First inode of a pid's block: `pid_base(pid) + n`, n = 0 the directory,
/// 1 cmdline, 2 stat, 3 status, 4 exe, 5 cwd, 6 the fd directory,
/// FD_LINKS + N the fd/N symlink.  The stride leaves room for every
/// descriptor number (MAX_FDS) inside the block.
fn pid_base(pid: u64) -> u64 {
    0x1000 + pid * PID_STRIDE
}

/// The per-pid files, in readdir order.  FD_LINKS and up are the fd/N
/// symlinks inside the fd directory, so these files live below that.
const PID_FILES: [(&str, u64, FileType); 9] = [
    ("cmdline", 1, FileType::Regular),
    ("stat", 2, FileType::Regular),
    ("status", 3, FileType::Regular),
    ("exe", 4, FileType::Symlink),
    ("cwd", 5, FileType::Symlink),
    ("fd", 6, FileType::Dir),
    ("statm", 7, FileType::Regular),
    ("comm", 8, FileType::Regular),
    ("maps", 9, FileType::Regular),
];

/// How many fd numbers a block has symlinks for, and the first one's offset.
const MAX_FD_ENTRIES: u64 = crate::user::fd::MAX_FDS as u64;
const FD_LINKS: u64 = 16;
/// Inodes per pid.
const PID_STRIDE: u64 = 0x1000;
const _: () = assert!(FD_LINKS + MAX_FD_ENTRIES <= PID_STRIDE);

// ------------------------------------------------------- the boot snapshot

use core::sync::atomic::Ordering;

/// The CPU the boot probe found (cpuinfo) and the loader's command line
/// (cmdline) -- set once from main.rs, read ever after.
struct BootInfo {
    brand: String,
    vendor: String,
    family: u32,
    model: u32,
    stepping: u32,
    cmdline: String,
}

static mut BOOT: Option<BootInfo> = None;
/// The root volume's boot-time name (the /proc/mounts source column), set
/// from fsys.rs while it mounts /.
static mut ROOT_SOURCE: Option<String> = None;

/// Record what the boot probe found (main.rs, once, before /proc is read).
pub fn set_boot_info(brand: &str, vendor: &str, family: u32, model: u32, stepping: u32, cmdline: &str) {
    // SAFETY: written once from the boot context, before any reader runs.
    unsafe {
        BOOT = Some(BootInfo {
            brand: String::from(brand),
            vendor: String::from(vendor),
            family,
            model,
            stepping,
            cmdline: String::from(cmdline),
        });
    }
}

/// Record the root volume's name (fsys.rs, while mounting /).
pub fn set_root_source(name: &str) {
    // SAFETY: written once from the boot context, before any reader runs.
    unsafe {
        ROOT_SOURCE = Some(String::from(name));
    }
}

/// The boot snapshot, if the boot recorded one.
fn boot() -> Option<&'static BootInfo> {
    // SAFETY: written once before the first reader; read-only ever after.
    unsafe { BOOT.as_ref() }
}

/// The root source, if the boot recorded one.
fn root_source() -> Option<&'static String> {
    // SAFETY: as `boot`.
    unsafe { ROOT_SOURCE.as_ref() }
}

/// Wall-clock seconds since boot, with two decimals (the uptime shape).
fn uptime_str() -> String {
    let ms = crate::hw::tick::uptime_ms();
    format!("{}.{:02} {}.{}\n", ms / 1000, (ms % 1000) / 10, ms / 1000, (ms % 1000) / 10)
}

/// The pmm's view of memory, MemTotal / MemFree style (kB, like Linux),
/// extended (phase 6) with the swap device, the per-process totals and the
/// fault / reclaim / OOM counters.
fn meminfo_str() -> String {
    let s = crate::mem::pmm::stats_snapshot();
    let total = s.managed_pages * 4;
    let free = s.free_pages.load(Ordering::Relaxed) * 4;
    // The file cache: what nobody maps of it is as good as free.
    let (cached, idle) = crate::mem::filemap::usage();
    let mut out = format!(
        "MemTotal:       {total} kB\nMemFree:        {free} kB\nMemAvailable:   {} kB\nCached:         {} kB\n",
        free + idle * 4,
        cached * 4
    );
    // Swap (phase 6): what the swap partition reports.
    let st = crate::mem::swap::slot_count();
    let su = crate::mem::swap::slots_used();
    out += &format!(
        "SwapTotal:      {} kB\nSwapFree:       {} kB\nSwapCached:     {} kB\n",
        st * 4,
        (st - su) * 4,
        su * 4
    );
    // Per-process totals (group leaders, so threads do not double count).
    let procs = crate::user::process::snapshot_table();
    let (rss, swp, vm, fmin, fmaj) = procs.iter().fold((0u64, 0u64, 0u64, 0u64, 0u64), |a, p| {
        (
            a.0 + p.rss_pages,
            a.1 + p.swap_pages,
            a.2 + p.vm_pages,
            a.3 + p.fault_min,
            a.4 + p.fault_maj,
        )
    });
    out += &format!(
        "VmUsed:         {} kB\nVmReserved:     {} kB\nSwapped:        {} kB\n",
        rss * 4,
        vm * 4,
        swp * 4
    );
    out += &format!(
        "Faults:         {} minor / {} major\nSwapIn:         {} pages\nSwapOut:        {} pages\nReclaimSweeps:  {} ({} pages evicted)\nOomKills:       {}\n",
        fmin,
        fmaj,
        crate::mem::swap::swap_in_count(),
        crate::mem::swap::swap_out_count(),
        crate::mem::reclaim::sweeps(),
        crate::mem::reclaim::pages_evicted(),
        crate::mem::reclaim::oom_kills()
    );
    out
}

/// One line per PCI function: `bb:dd.f cccc vvvv:dddd` (class+subclass,
/// vendor:device, hex).  infofetch reads the display controllers (class 03).
fn pci_str() -> String {
    let mut out = String::new();
    for d in crate::hw::pci::devices() {
        out.push_str(&format!(
            "{:02x}:{:02x}.{} {:02x}{:02x} {:04x}:{:04x}\n",
            d.bus, d.dev, d.func, d.class, d.subclass, d.vendor, d.device
        ));
    }
    out
}

fn mount_token(label: &str) -> String {
    let w: Vec<&str> = label.split_whitespace().collect();
    match w.as_slice() {
        ["disk", d, "partition", p] => format!("disk{d}p{p}"),
        ["disk", d] => format!("disk{d}"),
        [] => String::from("none"),
        _ => w.join("_"),
    }
}

fn mounts_str() -> String {
    let mut out = String::new();
    for m in vfs_mounts() {
        let src = if m.fs_name == "ext4" && m.path == "/" {
            root_source().map(|s| mount_token(s)).unwrap_or_else(|| "disk".to_string())
        } else {
            m.fs_name.to_string()
        };
        let opts = if m.read_only { "ro" } else { "rw" };
        out += &format!("{src} {} {} {} 0 0\n", m.path, m.fs_name, opts);
    }
    out
}

fn vfs_mounts() -> Vec<vfs::MountInfo> {
    crate::fs::fsys::vfs().mounts()
}

/// The aggregate CPU line of /proc/stat, in USER_HZ ticks (100 Hz): user,
/// nice, system, idle and the rest (iowait..guest_nice) zero.  Single CPU:
/// the per-cpu `cpu0` line repeats the aggregate (top's SMP toggle sees one).
fn stat_str() -> String {
    let procs = process::snapshot_table();
    let mut user = 0u64;
    let mut sys = 0u64;
    let mut running = 0u64;
    for p in &procs {
        user = user.saturating_add(p.user_used);
        sys = sys.saturating_add(p.sys_used);
        if p.state == process::State::Running {
            running += 1;
        }
    }
    let total = crate::hw::tick::ticks();
    let idle = total.saturating_sub(user.saturating_add(sys));
    let cpu = format!("{} 0 {} {} 0 0 0 0 0 0\n", user, sys, idle);
    let mut out = format!("cpu {}", cpu);
    out += &format!("cpu0 {}", cpu);
    out += &format!(
        "intr 0\nctxt 0\nbtime 0\nprocesses {}\nprocs_running {} 1\nprocs_blocked 0\n",
        procs.len(),
        running.max(1)
    );
    out
}

/// /proc/loadavg: the three load columns (the instantaneous runnable count
/// repeated -- this kernel keeps no exponential history), the runnable /
/// total pair and the highest pid.
fn loadavg_str() -> String {
    let procs = process::snapshot_table();
    let running = procs
        .iter()
        .filter(|p| p.state == process::State::Running)
        .count()
        .max(1);
    let last_pid = procs.iter().map(|p| p.pid).max().unwrap_or(0);
    format!(
        "{}.{:02} {}.{:02} {}.{:02} {}/{} {}\n",
        running, 0, running, 0, running, 0, running, procs.len(), last_pid
    )
}

/// The content of one inode, generated on demand.
fn content(ino: u64) -> Option<String> {
    Some(match ino {
        VERSION => crate::lib::uts::proc_version(),
        UPTIME => uptime_str(),
        MEMINFO => meminfo_str(),
        STAT => stat_str(),
        LOADAVG => loadavg_str(),
        STALLS => crate::lib::stall::report(),
        CPUINFO => {
            let b = boot()?;
            format!(
                "processor\t: 0\nvendor_id\t: {}\ncpu family\t: {}\nmodel\t\t: {}\nstepping\t: {}\nmodel name\t: {}\n",
                b.vendor, b.family, b.model, b.stepping, b.brand
            )
        }
        CMDLINE => {
            let b = boot()?;
            format!("{}\n", b.cmdline)
        }
        MOUNTS => mounts_str(),
        PCI => pci_str(),
        MODULES => crate::kmod::proc_modules(),
        KMSG => crate::lib::klog::text(),
        INTERRUPTS => crate::hw::msi::report(),
        ROUTE => crate::net::route_str(),
        RESOLV => crate::net::resolv_conf_str(),
        IF_INET6 => crate::net::if_inet6_str(),
        IPV6_ROUTE => crate::net::route6_str(),
        NEIGH => crate::net::neigh_str(),
        _ => return pid_content(ino),
    })
}

/// The per-pid files.
fn pid_content(ino: u64) -> Option<String> {
    let pid = (ino - 0x1000) / PID_STRIDE;
    let n = (ino - 0x1000) % PID_STRIDE;
    let p = process::snapshot_table().into_iter().find(|p| p.pid == pid)?;
    Some(match n {
        1 => {
            // argv, NUL separated, verbatim (an empty one stays empty).
            let mut s = String::new();
            for &b in p.argv.iter() {
                s.push(if b == 0 { '\0' } else { b as char })
            }
            if s.is_empty() {
                s.push('\0'); // like a kernel thread: one empty string
            }
            s
        }
        2 => {
            // The classic line, in the Linux field order `ps` / `top` parse:
            // 10-13 the fault counters, 14/15 utime/stime, 18/19 priority /
            // nice, 20 threads, 22 starttime, 23/24 vsize (bytes) / rss
            // (pages).  phase 6 fills the memory fields.
            let state = state_char(p.state);
            // 16 more fields (25..38) and 39 = processor, then the rest
            // through field 52, the full Linux layout htop parses.
            format!(
                "{} ({}) {} {} {} {} 0 0 0 {} 0 {} 0 {} {} 0 0 {} {} 1 0 {} {} {} 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0\n",
                p.pid,
                p.name,
                state,
                p.ppid,
                p.pgid,
                p.sid,
                p.fault_min,
                p.fault_maj,
                p.user_used,
                p.sys_used,
                p.prio,
                p.prio,
                p.start_tick,
                p.vm_pages * 4096,
                p.rss_pages
            )
        }
        3 => {
            let state = state_word(p.state);
            format!(
                "Name:\t{}\nState:\t{}\nPid:\t{}\nPPid:\t{}\nPGrp:\t{}\nSid:\t{}\nUid:\t0 0 0 0\nGid:\t0 0 0 0\nThreads:\t1\nVmSize:\t{} kB\nVmRSS:\t{} kB\nVmSwap:\t{} kB\nMinorFaults:\t{}\nMajorFaults:\t{}\n",
                p.name,
                state,
                p.pid,
                p.ppid,
                p.pgid,
                p.sid,
                p.vm_pages * 4,
                p.rss_pages * 4,
                p.swap_pages * 4,
                p.fault_min,
                p.fault_maj
            )
        }
        7 => {
            // statm: size resident shared text lib data dt, in pages.
            format!("{} {} 0 0 0 {} 0\n", p.vm_pages, p.rss_pages, p.rss_pages)
        }
        8 => format!("{}\n", p.name),
        9 => maps_str(p.pid)?,
        _ => return None,
    })
}

/// /proc/<pid>/maps: one Linux-format line per mapping
/// (`start-end perms offset dev inode [path]`).
fn maps_str(pid: u64) -> Option<String> {
    let maps = crate::user::process::maps_of(pid)?;
    let mut out = String::new();
    for m in maps {
        let r = if m.read { 'r' } else { '-' };
        let w = if m.write { 'w' } else { '-' };
        let x = if m.exec { 'x' } else { '-' };
        let s = if m.shared { 's' } else { 'p' };
        out += &format!(
            "{:x}-{:x} {}{}{}{} 00000000 00:00 0",
            m.start, m.end, r, w, x, s
        );
        if !m.label.is_empty() {
            out += &format!("    {}", m.label);
        }
        out.push('\n');
    }
    Some(out)
}

fn state_char(s: process::State) -> char {
    state_word(s).chars().next().unwrap_or('S')
}

fn state_word(s: process::State) -> &'static str {
    match s {
        process::State::Ready => "S (sleeping)",
        process::State::Running => "R (running)",
        process::State::Sleeping => "S (sleeping)",
        process::State::Waiting => "S (sleeping)",
        process::State::Zombie => "Z (zombie)",
    }
}

/// The stat of one inode, synthesized: regular files 0444, directories
/// 0555, the magic symlinks 0777.
fn stat_of(ino: u64, ftype: FileType) -> Stat {
    let mode = match ftype {
        FileType::Dir => 0o555,
        FileType::Symlink => 0o777,
        _ => 0o444,
    };
    let size = if ftype == FileType::Dir { 0 } else { content_len(ino) };
    Stat {
        dev: 0,
        ino,
        ftype,
        mode,
        size,
        nlink: 1,
        uid: 0,
        gid: 0,
        atime: vfs::now(),
        mtime: vfs::now(),
        ctime: vfs::now(),
        blocks: size.div_ceil(512),
    }
}

/// The content's length, generated (an unreadable file is still listable).
fn content_len(ino: u64) -> u64 {
    content(ino).map_or(0, |s| s.len() as u64)
}

// ------------------------------------------------------------------- the fs

pub struct ProcFs;

impl ProcFs {
    pub fn new() -> ProcFs {
        ProcFs
    }

    /// Whether `ino` is a live pid directory (or inside its block).
    fn pid_of(ino: u64) -> Option<u64> {
        if ino < pid_base(0) {
            return None;
        }
        let pid = (ino - 0x1000) / PID_STRIDE;
        process::snapshot_table().iter().any(|p| p.pid == pid).then_some(pid)
    }
}

impl FileSystem for ProcFs {
    fn fs_name(&self) -> &'static str {
        "procfs"
    }

    fn root(&self) -> u64 {
        ROOT
    }

    /// Read-only as a file system (nothing may write to the kernel's state
    /// through here).
    fn read_only(&self) -> bool {
        true
    }

    fn statfs(&mut self) -> FsResult<StatFs> {
        Ok(StatFs {
            block_size: 512,
            blocks: 0,
            free_blocks: 0,
            files: 7 + 16 * process::snapshot_table().len() as u64,
            free_files: 0,
            name_max: 255,
        })
    }

    fn stat(&mut self, ino: u64) -> FsResult<Stat> {
        match ino {
            ROOT => Ok(stat_of(ROOT, FileType::Dir)),
            VERSION | UPTIME | MEMINFO | CPUINFO | CMDLINE | MOUNTS | PCI | MODULES | KMSG | INTERRUPTS | ROUTE | RESOLV
            | STAT | LOADAVG | STALLS | IF_INET6 | IPV6_ROUTE | NEIGH => Ok(stat_of(ino, FileType::Regular)),
            SELF => Ok(stat_of(SELF, FileType::Symlink)),
            _ => {
                let pid = Self::pid_of(ino).ok_or(FsError::NotFound)?;
                match (ino - pid_base(pid)) % PID_STRIDE {
                    0 | 6 => Ok(stat_of(ino, FileType::Dir)),
                    1 | 2 | 3 | 7 | 8 | 9 => Ok(stat_of(ino, FileType::Regular)),
                    4 | 5 => Ok(stat_of(ino, FileType::Symlink)),
                    n if (FD_LINKS..FD_LINKS + MAX_FD_ENTRIES).contains(&n) => {
                        Ok(stat_of(ino, FileType::Symlink))
                    }
                    _ => Err(FsError::NotFound),
                }
            }
        }
    }

    fn lookup(&mut self, dir: u64, name: &str) -> FsResult<u64> {
        if dir == ROOT {
            return match name {
                "version" => Ok(VERSION),
                "uptime" => Ok(UPTIME),
                "meminfo" => Ok(MEMINFO),
                "cpuinfo" => Ok(CPUINFO),
                "stat" => Ok(STAT),
                "loadavg" => Ok(LOADAVG),
                "stalls" => Ok(STALLS),
                "pci" => Ok(PCI),
                "modules" => Ok(MODULES),
                "kmsg" => Ok(KMSG),
                "interrupts" => Ok(INTERRUPTS),
                "route" => Ok(ROUTE),
                "resolv.conf" => Ok(RESOLV),
                "if_inet6" => Ok(IF_INET6),
                "ipv6_route" => Ok(IPV6_ROUTE),
                "neigh" => Ok(NEIGH),
                "cmdline" => Ok(CMDLINE),
                "mounts" => Ok(MOUNTS),
                "self" => Ok(SELF),
                _ => {
                    let pid: u64 = match name.parse() {
                        Ok(p) if p > 0 => p,
                        _ => return Err(FsError::NotFound),
                    };
                    // Only live pids have a directory.
                    if process::snapshot_table().iter().any(|p| p.pid == pid) {
                        Ok(pid_base(pid))
                    } else {
                        Err(FsError::NotFound)
                    }
                }
            };
        }
        // A pid directory.
        let pid = Self::pid_of(dir).ok_or(FsError::NotDir)?;
        if dir == pid_base(pid) {
            for (n, off, _) in PID_FILES {
                if name == n {
                    return Ok(pid_base(pid) + off);
                }
            }
            return Err(FsError::NotFound);
        }
        // Its fd directory: one symlink per open number.
        if dir == pid_base(pid) + 6 {
            let fd: u64 = match name.parse() {
                Ok(f) if f < MAX_FD_ENTRIES => f,
                _ => return Err(FsError::NotFound),
            };
            if crate::user::fd::fd_names(pid).iter().any(|(n, _)| *n as u64 == fd) {
                return Ok(pid_base(pid) + FD_LINKS + fd);
            }
            return Err(FsError::NotFound);
        }
        Err(FsError::NotDir)
    }

    fn readdir(&mut self, dir: u64) -> FsResult<Vec<DirEntry>> {
        if dir == ROOT {
            let mut out = Vec::new();
            out.push(DirEntry { ino: ROOT, ftype: FileType::Dir, name: String::from(".") });
            out.push(DirEntry { ino: ROOT, ftype: FileType::Dir, name: String::from("..") });
            for (name, ino, ftype) in [
                ("version", VERSION, FileType::Regular),
                ("uptime", UPTIME, FileType::Regular),
                ("meminfo", MEMINFO, FileType::Regular),
                ("cpuinfo", CPUINFO, FileType::Regular),
                ("stat", STAT, FileType::Regular),
                ("loadavg", LOADAVG, FileType::Regular),
                ("stalls", STALLS, FileType::Regular),
                ("pci", PCI, FileType::Regular),
                ("modules", MODULES, FileType::Regular),
                ("kmsg", KMSG, FileType::Regular),
                ("interrupts", INTERRUPTS, FileType::Regular),
                ("route", ROUTE, FileType::Regular),
                ("resolv.conf", RESOLV, FileType::Regular),
                ("if_inet6", IF_INET6, FileType::Regular),
                ("ipv6_route", IPV6_ROUTE, FileType::Regular),
                ("neigh", NEIGH, FileType::Regular),
                ("cmdline", CMDLINE, FileType::Regular),
                ("mounts", MOUNTS, FileType::Regular),
                ("self", SELF, FileType::Symlink),
            ] {
                out.push(DirEntry { ino, ftype, name: String::from(name) });
            }
            for p in process::snapshot_table() {
                out.push(DirEntry {
                    ino: pid_base(p.pid),
                    ftype: FileType::Dir,
                    name: p.pid.to_string(),
                });
            }
            return Ok(out);
        }
        let pid = Self::pid_of(dir).ok_or(FsError::NotDir)?;
        if dir == pid_base(pid) {
            let mut out = Vec::new();
            out.push(DirEntry { ino: dir, ftype: FileType::Dir, name: String::from(".") });
            out.push(DirEntry { ino: ROOT, ftype: FileType::Dir, name: String::from("..") });
            for (name, off, ftype) in PID_FILES {
                out.push(DirEntry { ino: pid_base(pid) + off, ftype, name: String::from(name) });
            }
            return Ok(out);
        }
        // Its fd directory: the open numbers, in order.
        if dir == pid_base(pid) + 6 {
            let mut out = Vec::new();
            out.push(DirEntry { ino: dir, ftype: FileType::Dir, name: String::from(".") });
            out.push(DirEntry { ino: pid_base(pid), ftype: FileType::Dir, name: String::from("..") });
            for (n, _) in crate::user::fd::fd_names(pid) {
                out.push(DirEntry {
                    ino: pid_base(pid) + FD_LINKS + n as u64,
                    ftype: FileType::Symlink,
                    name: n.to_string(),
                });
            }
            return Ok(out);
        }
        Err(FsError::NotDir)
    }

    /// Generate the whole content, serve the slice at `off` (the seq_file
    /// shape -- these files are a few hundred bytes).
    fn read(&mut self, ino: u64, off: u64, buf: &mut [u8]) -> FsResult<usize> {
        match self.stat(ino) {
            Ok(s) if s.ftype == FileType::Dir => return Err(FsError::IsDir),
            Ok(_) => {}
            Err(e) => return Err(e),
        }
        let Some(s) = content(ino) else {
            return Err(FsError::NotFound);
        };
        let bytes = s.as_bytes();
        if off >= bytes.len() as u64 {
            return Ok(0); // EOF
        }
        let start = off as usize;
        let n = buf.len().min(bytes.len() - start);
        buf[..n].copy_from_slice(&bytes[start..start + n]);
        Ok(n)
    }

    /// The magic symlinks: /proc/self -> the caller's pid,
    /// /proc/<pid>/exe -> the binary it executed, /proc/<pid>/cwd -> the
    /// working directory it resolves its paths against, and
    /// /proc/<pid>/fd/N -> the description behind that number (phase
    /// 3.3.6: the path a file was opened from, the device's node, "pipe").
    fn readlink(&mut self, ino: u64) -> FsResult<String> {
        match ino {
            SELF => Ok(process::tgid().to_string()),
            _ => {
                let pid = Self::pid_of(ino).ok_or(FsError::Invalid)?;
                let n = (ino - pid_base(pid)) % PID_STRIDE;
                if n == 4 {
                    let p = process::snapshot_table().into_iter().find(|p| p.pid == pid);
                    match p {
                        Some(p) if !p.exe.is_empty() => Ok(p.exe),
                        _ => Ok(String::from("/")),
                    }
                } else if n == 5 {
                    let p = process::snapshot_table().into_iter().find(|p| p.pid == pid);
                    match p {
                        Some(p) if !p.cwd.is_empty() => Ok(p.cwd),
                        _ => Ok(String::from("/")),
                    }
                } else if (FD_LINKS..FD_LINKS + MAX_FD_ENTRIES).contains(&n) {
                    let fd = n - FD_LINKS;
                    match crate::user::fd::fd_names(pid).into_iter().find(|(k, _)| *k as u64 == fd) {
                        Some((_, name)) => Ok(name),
                        None => Err(FsError::NotFound), // closed between the look and the read
                    }
                } else {
                    Err(FsError::Invalid) // not a symlink
                }
            }
        }
    }
}
