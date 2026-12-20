// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// In-kernel unit tests of the x86-64 port (SMP trampoline template, per-CPU
// slots, the TSC/HPET clock arithmetic).  The framework is lib/ktest.rs; a
// port provides `TESTS` (possibly empty) and the runner appends it.

use alloc::format;
use alloc::string::String;

use crate::lib::ktest::Test;
use crate::{check, check_eq};

pub const TESTS: &[Test] = &[
    Test { name: "trampoline-layout", f: t_trampoline_layout },
    Test { name: "percpu-slots", f: t_percpu_slots },
    Test { name: "clock-scale", f: t_clock_scale },
    Test { name: "clock-monotonic", f: t_clock_monotonic },
];

/// The SMP trampoline template (phase 1.5): the first bytes must be the
/// real-mode entry (cli; xor ax,ax), the hand-encoded far jumps must point
/// at the 32/64-bit stages, and the GDT descriptors must be the flat
/// code32/data/code64 quads -- a corrupted template would triple-fault
/// every AP before any kernel code runs.
fn t_trampoline_layout() -> Result<(), String> {
    // SAFETY: the trampoline template is read-only .rodata.
    let t: &[u8] = unsafe {
        core::slice::from_raw_parts(
            (&raw const crate::arch::smp::__trampoline_start) as *const u8,
            (&raw const crate::arch::smp::__trampoline_end as *const u8 as usize)
                - (&raw const crate::arch::smp::__trampoline_start as *const u8 as usize),
        )
    };
    check!(t.len() >= 0x200);
    // 16-bit entry: fa 31 c0 (cli; xor ax,ax)
    check_eq!(t[0], 0xFA);
    check_eq!(t[1], 0x31);
    check_eq!(t[2], 0xC0);
    // far jmp ptr16:16 to 0x0008:0xa040 at offset 0x18 (ea 40 a0 08 00)
    check_eq!(t[0x18], 0xEA);
    check_eq!(t[0x19], 0x40);
    check_eq!(t[0x1A], 0xA0);
    // far jmp ptr16:32 to 0x0018:0xa0a0 at 0x78-ish: find ea a0 a0 00 00 18
    let found = t.windows(7).any(|w| w == [0xEA, 0xA0, 0xA0, 0x00, 0x00, 0x18, 0x00]);
    check!(found);
    // GDT at 0x140: null, 0x00cf9a000000ffff, 0x00cf92000000ffff, 0x00af9a000000ffff
    let q = |o: usize| -> u64 {
        let mut v = 0u64;
        for i in 0..8 {
            v |= (t[0x140 + o + i] as u64) << (8 * i);
        }
        v
    };
    check_eq!(q(0), 0);
    check_eq!(q(8), 0x00CF_9A00_0000_FFFF);
    check_eq!(q(16), 0x00CF_9200_0000_FFFF);
    check_eq!(q(24), 0x00AF_9A00_0000_FFFF);
    // GDTR at 0x1f8: limit 31, base 0xa140
    check_eq!(u16::from_le_bytes([t[0x1F8], t[0x1F9]]), 31);
    check_eq!(u32::from_le_bytes([t[0x1FA], t[0x1FB], t[0x1FC], t[0x1FD]]), 0xA140);
    Ok(())
}

/// Per-CPU bookkeeping (phase 1.5): the BSP must be slot 0, present and
/// online, and current_cpu() must agree.
fn t_percpu_slots() -> Result<(), String> {
    use crate::arch::smp;
    check_eq!(smp::current_cpu(), 0); // ktest runs on the BSP
    const ZERO: smp::CpuInfo =
        smp::CpuInfo { index: 0, lapic: 0, online: false, ticks: 0, ipis: 0, idles: 0 };
    let mut info = [ZERO; crate::arch::acpi::MAX_CPUS];
    let n = smp::snapshot(&mut info);
    check!(n >= 1);
    check_eq!(info[0].index, 0);
    check!(info[0].online);
    check!(info[0].lapic < 256);
    for c in &info[..n] {
        check!(c.index < crate::arch::acpi::MAX_CPUS);
    }
    Ok(())
}

/// The fixed-point cycles -> nanoseconds conversion (phase 3.5.1): exact for
/// round frequencies, no overflow after years of uptime, and the HPET's
/// wrap-safe elapsed count.
fn t_clock_scale() -> Result<(), String> {
    use crate::arch::{clock, hpet};
    // 1 GHz: one cycle is one ns.  2 GHz: two cycles per ns.
    let m = clock::mult_for(1_000_000_000);
    check_eq!(clock::scale(1_000_000_000, m), 1_000_000_000);
    let m = clock::mult_for(2_000_000_000);
    check_eq!(clock::scale(2_000_000_000, m), 1_000_000_000);
    // 3 GHz for ten years of cycles: must not overflow, and stay within 1 ppm.
    let m = clock::mult_for(3_000_000_000);
    let secs = 10u64 * 365 * 86_400;
    let ns = clock::scale(secs * 3_000_000_000, m);
    let want = secs * 1_000_000_000;
    check!(ns <= want && want - ns < want / 1_000_000);
    // HPET: a 32-bit counter that wrapped between two reads.
    check_eq!(hpet::elapsed_masked(0xFFFF_FFF0, 0x10, 0xFFFF_FFFF), 0x20);
    check_eq!(hpet::elapsed_masked(5, 9, u64::MAX), 4);
    Ok(())
}

/// `now_ns` never goes backwards and advances (busy loop, ~1 ms budget on
/// a fine clock; on the tick-count fallback only monotonicity is checked).
fn t_clock_monotonic() -> Result<(), String> {
    use crate::arch::clock;
    let a = clock::now_ns();
    let mut last = a;
    for _ in 0..10_000 {
        let n = clock::now_ns();
        check!(n >= last);
        last = n;
    }
    if clock::precise() {
        let t0 = clock::now_ns();
        while clock::now_ns() - t0 < 1_000_000 {}
        check!(clock::now_ns() - t0 >= 1_000_000);
    }
    Ok(())
}
