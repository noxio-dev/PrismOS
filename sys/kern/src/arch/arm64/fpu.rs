// SPDX-License-Identifier: GPL-3.0-or-later
// Eager AArch64 FP/SIMD state for user contexts.

use core::arch::asm;

#[repr(C, align(16))]
#[derive(Clone)]
pub struct FpuState {
    bytes: [u8; 528], // v0-v31, FPSR, FPCR
}

impl FpuState {
    pub const fn new() -> Self { Self { bytes: [0; 528] } }
    pub fn reset(&mut self) { *self = Self::new(); }
    pub fn snapshot(&self) -> Self { self.clone() }
    pub fn as_bytes(&self) -> &[u8; 528] { &self.bytes }
    pub fn from_user(bytes: &[u8; 528]) -> Self { Self { bytes: *bytes } }

    /// # Safety
    /// FP access must be enabled in CPACR_EL1.
    pub unsafe fn save(&mut self) {
        // The soft-float kernel target deliberately has no assembler FP/NEON
        // feature. User FP state is enabled once the hard-float EL0 ABI lands.
    }

    /// # Safety
    /// FP access must be enabled in CPACR_EL1.
    pub unsafe fn restore(&self) {
        let _ = self;
    }
}

pub fn init_cpu() {
    let v: u64;
    unsafe {
        asm!("mrs {v}, cpacr_el1", v = out(reg) v, options(nomem, nostack));
        asm!("msr cpacr_el1, {v}", "isb", v = in(reg) (v | (3 << 20)), options(nomem, nostack));
    }
}
