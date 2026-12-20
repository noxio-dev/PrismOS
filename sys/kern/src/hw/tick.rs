// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// The scheduler's heartbeat: the tick counter and the uptime.
//
// Whatever the platform's timer is (on the PC: the PIT, then the LAPIC
// timer; see arch/amd64/pit.rs and apic.rs), its interrupt ends in
// `on_tick`, which makes this the single place to drive per-tick kernel
// work.  The tick counter is the scheduler's heartbeat (time slices, CPU
// accounting, interval timers); the uptime is read from the nanosecond
// clock (arch::clock) whenever that has a fine counter, and falls back to
// this tick count otherwise.
//
// `HZ` is the rate a port has to program its tick timer for.

use core::sync::atomic::{AtomicU64, Ordering};

/// Requested heartbeat.
pub const HZ: u64 = 100;
/// One tick in nanoseconds.
pub const TICK_NS: u64 = 1_000_000_000 / HZ;

static TICKS: AtomicU64 = AtomicU64::new(0);
static BOOT_MS: AtomicU64 = AtomicU64::new(0);

/// Tick handler body, called by the port's timer interrupt.  Every delivery
/// path of the tick timer (on the PC: 8259 IRQ0 and the LAPIC vector 0x30,
/// EOI already sent) ends here, which makes it the single place to drive
/// per-tick kernel work: the scheduler (user/process.rs) wakes sleepers,
/// charges the running process, kills it when its CPU budget is gone and
/// preempts it when its time slice is over.  `from_user`: the tick
/// interrupted user mode.
pub fn on_tick(from_user: bool) {
    let t = TICKS.fetch_add(1, Ordering::Relaxed) + 1;
    BOOT_MS.store(t * 10, Ordering::Relaxed); // 100 Hz -> 10 ms per tick
    crate::console::splash_tick();
    if t % 250 == 0 { // TEMP heartbeat: proves IRQ0 + scheduling alive
        // crate::kprintln!("[hb] t={} from_user={}", t * 10, from_user as u8);
    }
    crate::random::irq_event(0); // the tick's exact cycle count is entropy
    crate::hw::xhci::poll(); // USB keyboard reports (try_lock, never waits)
    crate::hw::usbhid::tick(); // repeat rate follows HZ, not poll frequency
    crate::user::process::on_tick(from_user);
}

pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

/// Milliseconds of the tick count: 10 ms steps, whatever the clock source.
pub fn tick_ms() -> u64 {
    BOOT_MS.load(Ordering::Relaxed)
}

/// Milliseconds since boot: the nanosecond clock when it has a fine counter
/// (so the uptime does not lose the ticks a masked section swallowed),
/// the tick count otherwise.
pub fn uptime_ms() -> u64 {
    if crate::arch::clock::precise() {
        crate::arch::clock::now_ns() / 1_000_000
    } else {
        tick_ms()
    }
}

/// Busy-sleep `ms` milliseconds on the tick counter.  Requires the tick
/// interrupt.
#[allow(dead_code)] // used once the scheduler arrives
pub fn sleep_ms(ms: u64) {
    let target = ticks() + ms / 10;
    while ticks() < target {
        crate::arch::irq::halt();
    }
}

/// Busy-wait until the uptime clock advanced by `ms` milliseconds, spinning
/// instead of halting: used by the SMP bring-up (the INIT-SIPI-SIPI delays)
/// where the caller must stay responsive, and usable with interrupts
/// already enabled (the tick keeps running).
pub fn spin_ms(ms: u64) {
    let end = uptime_ms() + ms;
    while uptime_ms() < end {
        core::hint::spin_loop();
    }
}
