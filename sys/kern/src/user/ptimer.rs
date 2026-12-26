// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// POSIX per-process timers: timer_create and friends (syscalls 160..164).
//
// One table for the whole system, walked by the tick like the interval
// timers (process.rs), so an expiry has the tick's 10 ms resolution.  An
// expiry raises the timer's signal with `si_code` = SI_TIMER, the timer id,
// the overrun count and the caller's `sigev_value`.  Timers belong to the
// process (the thread group): fork does not copy them, execve and exit drop
// them.
//
// SIGEV_SIGNAL, SIGEV_NONE and SIGEV_THREAD_ID are served; SIGEV_THREAD is
// the libc's business (mlibc has no helper thread for it: -EINVAL).

use alloc::vec::Vec;
use core::ptr::addr_of_mut;

use crate::user::fd::{copy_in, copy_out};
use crate::user::process;
use crate::user::signal::{SigInfoRec, NSIG};
use crate::user::usermode::{EFAULT, EINVAL};

const EAGAIN: i64 = 11;
const SI_TIMER: i32 = -2;
const SIGEV_SIGNAL: i32 = 0;
const SIGEV_NONE: i32 = 1;
const SIGEV_THREAD_ID: i32 = 4;
const TIMER_ABSTIME: u64 = 1;
/// Timers of one process (Linux bounds them by RLIMIT_SIGPENDING).
const MAX_PER_PROCESS: usize = 64;

struct PTimer {
    id: u32,
    tgid: u64,
    /// The one thread to signal (SIGEV_THREAD_ID), 0 = the process.
    tid: u64,
    realtime: bool,
    /// 0 = SIGEV_NONE.
    sig: u64,
    value: u64,
    /// Next expiry on the timer's own clock (ns), 0 = disarmed.
    next: u64,
    interval: u64,
    /// Expiries since the last delivered signal, beyond the first.
    overrun: u32,
}

static mut TIMERS: Vec<PTimer> = Vec::new();
static mut NEXT_ID: u32 = 1;

/// Run `f` on the table with interrupts masked (the tick walks it).
fn with<R>(f: impl FnOnce(&mut Vec<PTimer>) -> R) -> R {
    let _g = crate::arch::irq::IrqGuard::new();
    // SAFETY: single CPU, interrupts masked by the guard.
    unsafe { f(&mut *addr_of_mut!(TIMERS)) }
}

fn clock_ns(realtime: bool) -> u64 {
    if realtime {
        crate::user::sysc::realtime_ns()
    } else {
        crate::arch::clock::now_ns()
    }
}

fn mine(t: &PTimer, id: u64) -> bool {
    t.id as u64 == id && t.tgid == process::tgid()
}

/// `timer_create(clock, sigevent, &id)` (160).  The kernel reads 24 bytes:
/// `sigev_value` u64, `sigev_notify` i32, `sigev_signo` i32, thread id u64.
pub fn sys_timer_create(clock: u64, ev_p: u64, id_p: u64) -> i64 {
    let realtime = match clock {
        0 => true,
        1 | 7 => false, // MONOTONIC, BOOTTIME
        _ => return -EINVAL,
    };
    let mut b = [0u8; 24];
    if ev_p != 0 && !copy_in(ev_p, 0, &mut b) {
        return -EFAULT;
    }
    let mut value = u64::from_le_bytes(b[0..8].try_into().unwrap());
    let notify = i32::from_le_bytes(b[8..12].try_into().unwrap());
    let mut sig = i32::from_le_bytes(b[12..16].try_into().unwrap()) as u64;
    let mut tid = u64::from_le_bytes(b[16..24].try_into().unwrap());
    if ev_p == 0 {
        sig = crate::user::signal::SIGALRM;
    }
    let me = process::tgid();
    match notify {
        SIGEV_NONE => sig = 0,
        SIGEV_SIGNAL => tid = 0,
        SIGEV_THREAD_ID => {
            if process::with_pid_mut(tid, |p| p.tgid) != Some(me) {
                return -EINVAL;
            }
        }
        _ => return -EINVAL,
    }
    if notify != SIGEV_NONE && !(1..NSIG as u64).contains(&sig) {
        return -EINVAL;
    }
    let id = with(|v| {
        if v.iter().filter(|t| t.tgid == me).count() >= MAX_PER_PROCESS || v.try_reserve(1).is_err() {
            return None;
        }
        // SAFETY: under the guard of `with`.
        let id = unsafe {
            let id = NEXT_ID;
            NEXT_ID = NEXT_ID.wrapping_add(1).max(1);
            id
        };
        if ev_p == 0 {
            value = id as u64; // POSIX: the default sigev_value is the timer id
        }
        v.push(PTimer { id, tgid: me, tid, realtime, sig, value, next: 0, interval: 0, overrun: 0 });
        Some(id)
    });
    let Some(id) = id else { return -EAGAIN };
    if !copy_out(id_p, 0, &(id as u64).to_le_bytes()) {
        with(|v| v.retain(|t| t.id != id));
        return -EFAULT;
    }
    0
}

fn spec_bytes(interval: u64, left: u64) -> [u8; 32] {
    let mut b = [0u8; 32];
    for (i, v) in [interval / 1_000_000_000, interval % 1_000_000_000, left / 1_000_000_000, left % 1_000_000_000]
        .iter()
        .enumerate()
    {
        b[i * 8..i * 8 + 8].copy_from_slice(&v.to_le_bytes());
    }
    b
}

fn current_spec(id: u64) -> Option<[u8; 32]> {
    with(|v| {
        v.iter().find(|t| mine(t, id)).map(|t| {
            // An armed timer never reports 0 left (that would read "disarmed").
            let left = if t.next == 0 { 0 } else { t.next.saturating_sub(clock_ns(t.realtime)).max(1) };
            spec_bytes(t.interval, left)
        })
    })
}

/// `timer_settime(id, flags, &new, &old)` (161); `flags` 1 = TIMER_ABSTIME.
pub fn sys_timer_settime(id: u64, flags: u64, new_p: u64, old_p: u64) -> i64 {
    let mut b = [0u8; 32];
    if new_p == 0 || !copy_in(new_p, 0, &mut b) {
        return -EFAULT;
    }
    let at = |i: usize| i64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().unwrap());
    let ns = |s: i64, n: i64| -> Option<u64> {
        if s < 0 || !(0..1_000_000_000).contains(&n) {
            return None;
        }
        Some((s as u64).saturating_mul(1_000_000_000).saturating_add(n as u64))
    };
    let (Some(interval), Some(value)) = (ns(at(0), at(1)), ns(at(2), at(3))) else { return -EINVAL };
    let Some(old) = current_spec(id) else { return -EINVAL };
    if old_p != 0 && !copy_out(old_p, 0, &old) {
        return -EFAULT;
    }
    with(|v| {
        if let Some(t) = v.iter_mut().find(|t| mine(t, id)) {
            t.overrun = 0;
            t.interval = interval;
            t.next = if value == 0 {
                0
            } else if flags & TIMER_ABSTIME != 0 {
                value
            } else {
                clock_ns(t.realtime).saturating_add(value)
            };
        }
    });
    0
}

/// `timer_gettime(id, &spec)` (162).
pub fn sys_timer_gettime(id: u64, spec_p: u64) -> i64 {
    match current_spec(id) {
        None => -EINVAL,
        Some(b) if copy_out(spec_p, 0, &b) => 0,
        Some(_) => -EFAULT,
    }
}

/// `timer_delete(id)` (163).
pub fn sys_timer_delete(id: u64) -> i64 {
    with(|v| match v.iter().position(|t| mine(t, id)) {
        Some(i) => {
            v.remove(i);
            0
        }
        None => -EINVAL,
    })
}

/// `timer_getoverrun(id)` (164).
pub fn sys_timer_getoverrun(id: u64) -> i64 {
    with(|v| v.iter().find(|t| mine(t, id)).map_or(-EINVAL, |t| t.overrun.min(i32::MAX as u32) as i64))
}

/// `execve` and the death of a process: its timers go.
pub fn drop_all(tgid: u64) {
    with(|v| v.retain(|t| t.tgid != tgid));
}

/// The tick: raise the signal of every timer that is due.  IRQ context, no
/// allocation: `process::raise_from_tick` only flips bits.
pub fn tick() {
    // SAFETY: tick handler, IF=0, single CPU.
    let v = unsafe { &mut *addr_of_mut!(TIMERS) };
    for t in v.iter_mut() {
        if t.next == 0 {
            continue;
        }
        let now = clock_ns(t.realtime);
        if now < t.next {
            continue;
        }
        let missed = if t.interval == 0 {
            t.next = 0;
            0
        } else {
            let k = (now - t.next) / t.interval;
            t.next += (k + 1) * t.interval;
            k
        };
        if t.sig == 0 {
            continue;
        }
        let rec = SigInfoRec { code: SI_TIMER, pid: t.id, uid: missed as u32, addr: 0, value: t.value };
        let to = if t.tid != 0 { t.tid } else { t.tgid };
        if process::raise_from_tick(to, t.sig, rec) {
            t.overrun = missed as u32;
        } else {
            // Still pending from the previous expiry: this one is an overrun.
            t.overrun = t.overrun.saturating_add(missed as u32 + 1);
        }
    }
}
