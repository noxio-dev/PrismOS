// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Nanosecond clock, arm64: the generic timer's virtual counter (CNTVCT_EL0)
// at the frequency CNTFRQ_EL0 reports (firmware sets it; 62.5 MHz on QEMU
// `virt`).  Always a fine, invariant counter, so `precise()` is true and
// there is no PIT-style fallback.
//
// Same names as arch/amd64/clock.rs where the portable code uses them:
// `now_ns`, `precise`, `init`.

use core::arch::asm;
use core::sync::atomic::{AtomicU64, Ordering};

/// Counter value at `init`: `now_ns` counts from there, like the x86 clock.
static BASE: AtomicU64 = AtomicU64::new(0);

#[inline]
fn counter() -> u64 {
    let v: u64;
    // SAFETY: read-only register; the ISB keeps the read from being
    // speculated ahead of earlier instructions.
    unsafe { asm!("isb", "mrs {}, cntvct_el0", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v
}

pub fn counter_value() -> u64 { counter() }

/// Counter frequency in Hz.
#[inline]
pub fn freq() -> u64 {
    let f: u64;
    // SAFETY: read-only register.
    unsafe { asm!("mrs {}, cntfrq_el0", out(reg) f, options(nomem, nostack, preserves_flags)) };
    f
}

/// Start the clock: `now_ns` is the uptime from here.
pub fn init() {
    BASE.store(counter(), Ordering::Relaxed);
}

/// True when the clock is finer than a tick -- always, on arm64.
pub fn precise() -> bool {
    true
}

/// Monotonic nanoseconds since `init` (since the counter started, before it).
pub fn now_ns() -> u64 {
    let t = counter().wrapping_sub(BASE.load(Ordering::Relaxed));
    let f = freq();
    if f == 0 {
        return 0; // firmware did not program CNTFRQ_EL0
    }
    // Split to avoid a 128-bit multiply: rem < f, so rem * 1e9 fits a u64
    // for any f below ~18 GHz.
    (t / f) * 1_000_000_000 + (t % f) * 1_000_000_000 / f
}
