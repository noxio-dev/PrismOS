// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// CPU identification and small CPU primitives, arm64.

use core::arch::asm;

/// ELF `AT_HWCAP` for user space.  The target is soft-float and no FP state
/// is saved yet (arch::fpu), so advertise nothing; FP / ASIMD (bits 0 / 1 of
/// the arm64 HWCAP) come with the fpu module.
pub fn hwcap() -> u64 {
    0
}

/// The current frame pointer (x29): `[fp]` = caller's fp, `[fp+8]` = return
/// address, the same chain shape as x86-64 with frame pointers forced on.
#[inline(always)]
pub fn frame_pointer() -> u64 {
    let fp: u64;
    // SAFETY: plain register read.
    unsafe { asm!("mov {}, x29", out(reg) fp, options(nomem, nostack, preserves_flags)) };
    fp
}

/// Spin-loop hint.
#[inline(always)]
pub fn relax() {
    // SAFETY: `yield` is a hint with no architectural effect.
    unsafe { asm!("yield", options(nomem, nostack, preserves_flags)) };
}

// ------------------------------------------------------------ identification

/// CPU identification from MIDR_EL1 and the ID_AA64* registers; the same
/// shape main.rs uses on x86 (`detect`, `vendor`, `brand`, `family`, `model`,
/// `stepping`, `features_into`).  Mapping: family = the MIDR architecture
/// field, model = the part number, stepping = variant.revision packed.
pub struct Cpu {
    midr: u64,
    isar0: u64,
    pfr0: u64,
}

fn mrs_midr() -> u64 {
    let v: u64;
    // SAFETY: read-only ID register.
    unsafe { asm!("mrs {}, midr_el1", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v
}

fn mrs_isar0() -> u64 {
    let v: u64;
    // SAFETY: read-only ID register.
    unsafe { asm!("mrs {}, id_aa64isar0_el1", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v
}

fn mrs_pfr0() -> u64 {
    let v: u64;
    // SAFETY: read-only ID register.
    unsafe { asm!("mrs {}, id_aa64pfr0_el1", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v
}

fn push(buf: &mut [u8], n: &mut usize, s: &str) {
    let need = s.len() + usize::from(*n != 0);
    if *n + need > buf.len() {
        return;
    }
    if *n != 0 {
        buf[*n] = b' ';
        *n += 1;
    }
    buf[*n..*n + s.len()].copy_from_slice(s.as_bytes());
    *n += s.len();
}

impl Cpu {
    pub fn detect() -> Cpu {
        Cpu { midr: mrs_midr(), isar0: mrs_isar0(), pfr0: mrs_pfr0() }
    }

    /// MIDR_EL1.Implementer.
    pub fn vendor(&self) -> &str {
        match (self.midr >> 24) & 0xff {
            0x41 => "ARM",
            0x42 => "Broadcom",
            0x43 => "Cavium",
            0x46 => "Fujitsu",
            0x4e => "NVIDIA",
            0x51 => "Qualcomm",
            0x61 => "Apple",
            0x69 => "Intel",
            _ => "unknown",
        }
    }

    /// Marketing name for the common ARM part numbers.
    pub fn brand(&self) -> &str {
        if (self.midr >> 24) & 0xff != 0x41 {
            return "unknown";
        }
        match self.model() {
            0xd03 => "Cortex-A53",
            0xd05 => "Cortex-A55",
            0xd07 => "Cortex-A57",
            0xd08 => "Cortex-A72",
            0xd09 => "Cortex-A73",
            0xd0a => "Cortex-A75",
            0xd0b => "Cortex-A76",
            0xd0c => "Neoverse-N1",
            0xd40 => "Neoverse-V1",
            0xd44 => "Cortex-X1",
            0xd49 => "Neoverse-N2",
            0xd4f => "Neoverse-V2",
            _ => "unknown",
        }
    }

    /// MIDR_EL1.Architecture (0xf = "see the ID_* registers").
    pub fn family(&self) -> u32 {
        ((self.midr >> 16) & 0xf) as u32
    }

    /// MIDR_EL1.PartNum.
    pub fn model(&self) -> u32 {
        ((self.midr >> 4) & 0xfff) as u32
    }

    /// MIDR_EL1.Variant (high nibble) and Revision (low nibble).
    pub fn stepping(&self) -> u32 {
        ((((self.midr >> 20) & 0xf) << 4) | (self.midr & 0xf)) as u32
    }

    /// Space-separated feature names (Linux's /proc/cpuinfo spelling) written
    /// into `buf`; truncated if it does not fit.
    pub fn features_into<'a>(&self, buf: &'a mut [u8]) -> &'a str {
        let mut n = 0usize;
        let (p, i) = (self.pfr0, self.isar0);
        if (p >> 16) & 0xf != 0xf {
            push(buf, &mut n, "fp");
        }
        if (p >> 20) & 0xf != 0xf {
            push(buf, &mut n, "asimd");
        }
        if (p >> 32) & 0xf != 0 {
            push(buf, &mut n, "sve");
        }
        if (i >> 4) & 0xf != 0 {
            push(buf, &mut n, "aes");
        }
        if (i >> 4) & 0xf >= 2 {
            push(buf, &mut n, "pmull");
        }
        if (i >> 8) & 0xf != 0 {
            push(buf, &mut n, "sha1");
        }
        if (i >> 12) & 0xf != 0 {
            push(buf, &mut n, "sha2");
        }
        if (i >> 16) & 0xf != 0 {
            push(buf, &mut n, "crc32");
        }
        if (i >> 20) & 0xf != 0 {
            push(buf, &mut n, "atomics");
        }
        if (i >> 28) & 0xf != 0 {
            push(buf, &mut n, "asimdrdm");
        }
        if (i >> 60) & 0xf != 0 {
            push(buf, &mut n, "rng");
        }
        let out: &'a [u8] = &buf[..n];
        core::str::from_utf8(out).unwrap_or("")
    }
}
