// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Boot profiler: where does the time between the kernel's entry point and
// the start of init go?  `bootprof` on the kernel command line prints one
// line per boot step, with its duration, right before init is started:
//
//   kernel_options="bootprof"
//
// `mark(name)` closes the step that began at the previous mark.  It only
// stores a raw cycle count, so it works from the first instruction on, long
// before the clock is calibrated and the heap exists, and it costs a few
// nanoseconds when the option is absent.  The cycles are converted when the
// report is printed, with the frequency the clock measured meanwhile.
//
// Boot context only: one CPU, never called from an interrupt.

use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::arch::clock;
use crate::hw::hal::Global;

const MAX_MARKS: usize = 48;

static START: AtomicU64 = AtomicU64::new(0);
static COUNT: AtomicUsize = AtomicUsize::new(0);
static MARKS: Global<[(&'static str, u64); MAX_MARKS]> = Global::new([("", 0); MAX_MARKS]);

/// Start the measurement: the first thing the kernel does.
pub fn start() {
    START.store(clock::rdtsc_ordered(), Ordering::Relaxed);
}

/// The boot step `name` just finished.  Marks beyond the table are dropped.
pub fn mark(name: &'static str) {
    let n = COUNT.load(Ordering::Relaxed);
    if n < MAX_MARKS {
        // SAFETY: boot context only (see above), no other reference is live.
        unsafe { MARKS.get()[n] = (name, clock::rdtsc_ordered()) };
        COUNT.store(n + 1, Ordering::Relaxed);
    }
}

/// Print the report when the command line asks for it.
pub fn report(cmdline: &str) {
    if !cmdline.split_whitespace().any(|o| o == "bootprof") {
        return;
    }
    let hz = clock::tsc_hz();
    if hz == 0 {
        crate::kprintln!("bootprof: no calibrated TSC, nothing to report");
        return;
    }
    let us = |cycles: u64| (cycles as u128 * 1_000_000 / hz as u128) as u64;
    // SAFETY: boot context only (see above), nobody writes any more.
    let marks = unsafe { &MARKS.get()[..COUNT.load(Ordering::Relaxed)] };
    let start = START.load(Ordering::Relaxed);
    let total = marks.last().map_or(0, |m| us(m.1.wrapping_sub(start)));
    crate::kprintln!("bootprof:      took ms     at ms     %  step");
    let mut prev = start;
    for &(name, t) in marks {
        let (took, at) = (us(t.wrapping_sub(prev)), us(t.wrapping_sub(start)));
        let permille = took * 1000 / total.max(1);
        crate::kprintln!(
            "bootprof: {:>8}.{:03} {:>5}.{:03} {:>3}.{}  {}",
            took / 1000,
            took % 1000,
            at / 1000,
            at % 1000,
            permille / 10,
            permille % 10,
            name
        );
        prev = t;
    }
    crate::kprintln!("bootprof: total {}.{:03} ms from kernel entry to init", total / 1000, total % 1000);
}
