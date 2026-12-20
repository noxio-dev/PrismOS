// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Hardware entropy sources, arm64.  The cycle counter is CNTVCT_EL0; the
// hardware RNG is FEAT_RNG (RNDR / RNDRRS), present when
// ID_AA64ISAR0_EL1.RNDR != 0 (ARMv8.5; absent on QEMU's default CPUs, so the
// portable code falls back to its own pool there).

use core::arch::asm;

/// A free-running counter for jitter and timing.
pub fn cycle_counter() -> u64 {
    let v: u64;
    // SAFETY: read-only register.
    unsafe { asm!("isb", "mrs {}, cntvct_el0", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v
}

fn isar0() -> u64 {
    let v: u64;
    // SAFETY: read-only ID register.
    unsafe { asm!("mrs {}, id_aa64isar0_el1", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v
}

pub fn has_hw_rng() -> bool {
    (isar0() >> 60) & 0xf != 0
}

/// RNDRRS comes with RNDR when the feature is implemented.
pub fn has_hw_seed() -> bool {
    has_hw_rng()
}

/// RNDR: a random 64-bit value, or None when the generator reports failure
/// (it clears Z... sets NZCV to 0b0100 on failure) ten times in a row.
pub fn hw_rng64() -> Option<u64> {
    if !has_hw_rng() {
        return None;
    }
    for _ in 0..10 {
        let v: u64;
        let ok: u64;
        // SAFETY: RNDR is read-only; `cset ne` turns "Z clear" (success)
        // into 1.  Flags are clobbered by design (no preserves_flags).
        unsafe {
            asm!("mrs {v}, s3_3_c2_c4_0", "cset {ok}, ne",
                 v = out(reg) v, ok = out(reg) ok, options(nomem, nostack));
        }
        if ok != 0 {
            return Some(v);
        }
    }
    None
}

/// RNDRRS: like RNDR, but reseeded from the true entropy source first.
pub fn hw_seed64() -> Option<u64> {
    if !has_hw_seed() {
        return None;
    }
    for _ in 0..10 {
        let v: u64;
        let ok: u64;
        // SAFETY: as in `hw_rng64`.
        unsafe {
            asm!("mrs {v}, s3_3_c2_c4_1", "cset {ok}, ne",
                 v = out(reg) v, ok = out(reg) ok, options(nomem, nostack));
        }
        if ok != 0 {
            return Some(v);
        }
    }
    None
}
