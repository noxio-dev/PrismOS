// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Hardware entropy sources for the kernel CSPRNG (random.rs).  Every port
// provides this module with the same names (see arch/README.md):
//
//   cycle_counter()  free-running CPU cycle counter, the raw material of the
//                    jitter and interrupt-timing entropy
//   has_hw_rng() / hw_rng64()    the CPU's conditioning generator, if any
//   has_hw_seed() / hw_seed64()  the CPU's true-random seed source, if any
//
// A port with no hardware generator answers `false` / `None`; the CSPRNG
// then runs on the jitter and interrupt timing alone.
//
// x86-64: RDTSC, RDRAND, RDSEED (CPUID-gated).

use core::arch::asm;

/// The CPU cycle counter (RDTSC).
#[inline]
pub fn cycle_counter() -> u64 {
    // SAFETY: rdtsc exists on every x86-64 CPU.
    unsafe { core::arch::x86_64::_rdtsc() }
}

/// RDRAND available (CPUID.1:ECX[30])?
pub fn has_hw_rng() -> bool {
    super::cpu::cpuid(1, 0).ecx & (1 << 30) != 0
}

/// RDSEED available (CPUID.7:EBX[18])?
pub fn has_hw_seed() -> bool {
    super::cpu::cpuid(0, 0).eax >= 7 && super::cpu::cpuid(7, 0).ebx & (1 << 18) != 0
}

/// One 64-bit word from RDRAND, retried a few times; `None` if it keeps
/// reporting failure.  Call only when [`has_hw_rng`] is true.
pub fn hw_rng64() -> Option<u64> {
    for _ in 0..10 {
        let v: u64;
        let ok: u8;
        // SAFETY: the caller checked cpuid.1:ecx[30]; CF reports success.
        unsafe {
            asm!("rdrand {v}", "setc {ok}", v = out(reg) v, ok = out(reg_byte) ok, options(nomem, nostack));
        }
        if ok != 0 {
            return Some(v);
        }
    }
    None
}

/// One 64-bit word from RDSEED, retried with a pause between attempts;
/// `None` if the entropy pool stays empty.  Call only when [`has_hw_seed`]
/// is true.
pub fn hw_seed64() -> Option<u64> {
    for _ in 0..64 {
        let v: u64;
        let ok: u8;
        // SAFETY: the caller checked cpuid.7:ebx[18]; CF reports success.
        unsafe {
            asm!("rdseed {v}", "setc {ok}", v = out(reg) v, ok = out(reg_byte) ok, options(nomem, nostack));
        }
        if ok != 0 {
            return Some(v);
        }
        core::hint::spin_loop();
    }
    None
}
