// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Stall profiler: what keeps the machine from answering?  The kernel is not
// preemptible, so a system call that computes or waits for the disk holds
// everybody, and a process that was just woken waits for the CPU.  `stall` on
// the kernel command line counts both, per program, in /proc/stalls:
//
//   syscall N   time the CPU stayed in the kernel for one call (without the
//               time the caller was parked)
//   fault       the same for a page fault
//   commit      the same for the background commit of the file system
//   wait        from the wake-up of a process to its turn on the CPU
//
// and, below, who makes the most system calls (a program that spins shows
// there).  Only stretches of `MIN_US` or more are kept, since boot.
// Without the option it costs one relaxed load per call.
//
// Everything here runs with interrupts masked, on the one CPU that schedules.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::hw::hal::Global;

const MIN_US: u64 = 1000;
/// Lines of the table of calls.
const MAX_CALLS: usize = 40;
/// Kinds beyond the system call numbers.
pub const FAULT: u64 = 1000;
pub const COMMIT: u64 = 1001;
pub const WAIT: u64 = 1002;
/// The process runs in ring 3.
pub const USER: u64 = u64::MAX;

#[derive(Default)]
struct Stat {
    count: u64,
    total_us: u64,
    max_us: u64,
}

static ON: AtomicBool = AtomicBool::new(false);
/// Start of the current stretch.
static SINCE: AtomicU64 = AtomicU64::new(0);
/// System calls made, by (process, number).
static CALLS: Global<BTreeMap<(u64, u64), u64>> = Global::new(BTreeMap::new());
static STATS: Global<BTreeMap<(u64, String), Stat>> = Global::new(BTreeMap::new());

pub fn init(cmdline: &str) {
    ON.store(cmdline.split_whitespace().any(|o| o == "stall"), Ordering::Relaxed);
}

#[inline]
pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// The kernel starts to work for the running process (again).
#[inline]
pub fn begin() {
    if on() {
        SINCE.store(crate::arch::clock::now_ns(), Ordering::Relaxed);
    }
}

/// The stretch is over: the process returns to ring 3 or is parked.
#[inline]
pub fn end(kind: u64) {
    if on() {
        let since = SINCE.swap(0, Ordering::Relaxed);
        if since != 0 {
            add(kind, crate::arch::clock::now_ns().saturating_sub(since));
        }
    }
}

/// The running process makes system call `nr`.
pub fn call(nr: u64) {
    if let Some(p) = crate::user::process::current() {
        // SAFETY: interrupts masked, one CPU, no re-entry.
        let calls = unsafe { CALLS.get() };
        match calls.get_mut(&(p.pid, nr)) {
            Some(n) => *n += 1,
            None => {
                calls.insert((p.pid, nr), 1);
            }
        }
    }
}

/// Count one stretch of `ns` for the running process.
pub fn add(kind: u64, ns: u64) {
    let us = ns / 1000;
    if !on() || us < MIN_US {
        return;
    }
    let name = crate::user::process::current().map_or(String::from("kernel"), |p| p.name.clone());
    // SAFETY: interrupts masked, one CPU, no re-entry.
    let s = unsafe { STATS.get() }.entry((kind, name)).or_default();
    s.count += 1;
    s.total_us += us;
    s.max_us = s.max_us.max(us);
}

/// The text of /proc/stalls, worst total first.
pub fn report() -> String {
    if !on() {
        return String::from("off: boot with `stall` on the kernel command line\n");
    }
    // SAFETY: as in `add`.
    let mut rows: Vec<_> = unsafe { STATS.get() }.iter().collect();
    rows.sort_by_key(|r| core::cmp::Reverse(r.1.total_us));
    let mut out = String::from(" total ms   max ms  count  what         program\n");
    for ((kind, name), s) in rows {
        let what = match *kind {
            FAULT => String::from("fault"),
            COMMIT => String::from("commit"),
            WAIT => String::from("wait"),
            n => alloc::format!("syscall {}", n),
        };
        out += &alloc::format!(
            "{:>7}.{} {:>6}.{} {:>6}  {:<12} {}\n",
            s.total_us / 1000,
            s.total_us / 100 % 10,
            s.max_us / 1000,
            s.max_us / 100 % 10,
            s.count,
            what,
            name
        );
    }
    // SAFETY: as in `add`.
    let mut calls: Vec<_> = unsafe { CALLS.get() }.iter().collect();
    calls.sort_by_key(|r| core::cmp::Reverse(*r.1));
    out += "\n    calls  syscall  pid  program\n";
    for ((pid, nr), n) in calls.into_iter().take(MAX_CALLS) {
        let name = crate::user::process::with_pid_mut(*pid, |p| p.name.clone()).unwrap_or_default();
        out += &alloc::format!("{:>9}  {:>7}  {:>3}  {}\n", n, nr, pid, name);
    }
    out
}
