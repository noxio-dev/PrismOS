// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// The arm64 trap frame: what the exception vectors will push when an
// exception or IRQ interrupts EL0 / EL1.  The accessors are the ones
// arch/README.md asks for ("Known couplings": `TrapFrame` fields), so the
// portable syscall / signal / fault code can stop spelling x86 register
// names.  Linux arm64 syscall ABI: number in x8, arguments x0-x5, result x0.

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Arm64Frame {
    /// x0..x30 (x30 = lr)
    pub x: [u64; 31],
    /// SP_EL0 of the interrupted context
    pub sp: u64,
    /// ELR_EL1: where to resume
    pub pc: u64,
    /// SPSR_EL1: saved PSTATE
    pub pstate: u64,
    /// ESR_EL1: exception syndrome
    pub esr: u64,
    /// FAR_EL1: faulting address (data / instruction aborts)
    pub far: u64,
}

impl Arm64Frame {
    pub const fn zeroed() -> Self {
        Arm64Frame { x: [0; 31], sp: 0, pc: 0, pstate: 0, esr: 0, far: 0 }
    }

    /// Syscall number (x8).
    #[inline]
    pub fn syscall_nr(&self) -> u64 {
        self.x[8]
    }

    /// Syscall argument `n` (0..=5 -> x0..x5).
    #[inline]
    pub fn arg(&self, n: usize) -> u64 {
        self.x[n]
    }

    /// Set the return value (x0).
    #[inline]
    pub fn set_ret(&mut self, v: u64) {
        self.x[0] = v;
    }

    #[inline]
    pub fn pc(&self) -> u64 {
        self.pc
    }

    #[inline]
    pub fn sp(&self) -> u64 {
        self.sp
    }

    /// Did the exception come from EL0?  (SPSR.M[3:0] == 0b0000.)
    #[inline]
    pub fn from_user(&self) -> bool {
        self.pstate & 0xf == 0
    }

    /// The CPU's trap number (arm64: the ESR_EL1 exception class).
    #[inline]
    pub fn trap_number(&self) -> u64 {
        (self.esr >> 26) & 0x3f
    }

    /// The page-fault error code in x86 format (what `mem/vmm.rs` decodes):
    /// bit 0 present (permission fault, not translation), 1 write (WnR),
    /// 2 user (abort from EL0), 4 instruction fetch.  Decoded from ESR_EL1.
    pub fn fault_code(&self) -> u64 {
        let ec = (self.esr >> 26) & 0x3f;
        let iss = self.esr & 0x1ff_ffff;
        let mut e = 0u64;
        if iss & 0x3c == 0x0c {
            e |= 1; // DFSC / IFSC 0b0011xx: permission fault, so the page exists
        }
        if (ec == 0x24 || ec == 0x25) && iss & (1 << 6) != 0 {
            e |= 2; // data abort with WnR
        }
        if ec == 0x20 || ec == 0x24 {
            e |= 4; // abort taken from a lower exception level (EL0)
        }
        if ec == 0x20 || ec == 0x21 {
            e |= 16; // instruction abort
        }
        e
    }

    #[inline]
    pub fn set_sp(&mut self, v: u64) {
        self.sp = v;
    }

    /// Resume with interrupts on and single-step off (DAIF clear, SPSR.SS clear).
    #[inline]
    pub fn resume_flags(&mut self) {
        self.pstate &= !((0xF << 6) | (1 << 21));
    }

    /// Belt and braces: make sure the frame returns to EL0t.
    #[inline]
    pub fn ensure_user_mode(&mut self) {
        self.pstate &= !0xF;
    }

    /// Print the general registers (fatal-fault report).
    pub fn dump_regs(&self) {
        let x = &self.x;
        crate::kprintln!("x0  {:#018x}  x1  {:#018x}  x2  {:#018x}  x3  {:#018x}", x[0], x[1], x[2], x[3]);
        crate::kprintln!("x4  {:#018x}  x5  {:#018x}  x6  {:#018x}  x7  {:#018x}", x[4], x[5], x[6], x[7]);
        crate::kprintln!("x8  {:#018x}  x9  {:#018x}  x10 {:#018x}  x11 {:#018x}", x[8], x[9], x[10], x[11]);
        crate::kprintln!("x12 {:#018x}  x13 {:#018x}  x14 {:#018x}  x15 {:#018x}", x[12], x[13], x[14], x[15]);
        crate::kprintln!("x16 {:#018x}  x17 {:#018x}  x18 {:#018x}  x19 {:#018x}", x[16], x[17], x[18], x[19]);
        crate::kprintln!("x20 {:#018x}  x21 {:#018x}  x22 {:#018x}  x23 {:#018x}", x[20], x[21], x[22], x[23]);
        crate::kprintln!("x24 {:#018x}  x25 {:#018x}  x26 {:#018x}  x27 {:#018x}", x[24], x[25], x[26], x[27]);
        crate::kprintln!("x28 {:#018x}  x29 {:#018x}  x30 {:#018x}  sp  {:#018x}", x[28], x[29], x[30], self.sp);
        crate::kprintln!("pc  {:#018x}  pstate {:#010x}  esr {:#010x}  far {:#018x}", self.pc, self.pstate, self.esr, self.far);
    }
}
