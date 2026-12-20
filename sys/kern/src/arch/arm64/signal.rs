// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Signal frames, arm64: the Linux aarch64 `rt_sigframe`.  Same five items as
// arch/amd64/signal.rs (see there and arch/README.md for the split with
// user/signal.rs).
//
// Frame, from the new sp upward (all 16-aligned, no red zone on AArch64):
//
//   0     siginfo_t      128 bytes
//   128   ucontext_t
//           0    uc_flags      u64
//           8    uc_link       u64
//           16   uc_stack      { ss_sp u64, ss_flags i32 (+4 pad), ss_size u64 }
//           40   uc_sigmask    128 bytes (the first word is ours)
//           176  uc_mcontext   (16-aligned) { fault_address u64, regs[31] u64,
//                               sp u64, pc u64, pstate u64 }
//           464  __reserved    context records, ended by a zero record
//           480  (end)
//
// The handler is entered with x0 = signal, x1 = &siginfo, x2 = &ucontext,
// x30 (lr) = the restorer / trampoline (`mov x8, #139; svc #0`), sp = the
// frame, so the restorer's `rt_sigreturn` finds the frame at sp.
//
// NOT DONE: the FP/SIMD context record (`fpsimd_context`, magic 0x46508001,
// v0-v31 + fpsr + fpcr) -- it comes with arch::fpu; until then the reserved
// area holds the terminator only and the FP registers are not saved.

use alloc::vec;

use super::frame::Arm64Frame as TrapFrame;
use crate::mem::vmm::{USER_BASE, USER_END};
use crate::user::signal::{SigBuilt, SigSetup, SI_SIZE};

const UC_OFF: usize = SI_SIZE;
const UC_STACK: usize = 16;
const UC_SIGMASK: usize = 40;
const SC_FAULT: usize = 176;
const SC_REGS: usize = 184;
const SC_SP: usize = SC_REGS + 31 * 8; // 432
const SC_PC: usize = SC_SP + 8; // 440
const SC_PSTATE: usize = SC_PC + 8; // 448
const SC_RESERVED: usize = 464;
const UC_SIZE: usize = SC_RESERVED + 16;
const FRAME_SIZE: usize = SI_SIZE + UC_SIZE;

/// PSTATE bits a user context may carry back: NZCV.  Mode (EL0t) and DAIF
/// are forced, so a crafted frame cannot reach EL1 or mask interrupts.
const PSTATE_USER_MASK: u64 = 0xF000_0000;

/// At `rt_sigreturn` sp points at the start of the frame (siginfo first).
pub const SIGRET_SIZE: usize = FRAME_SIZE;

pub fn sigreturn_addr(frame: &TrapFrame) -> u64 {
    frame.sp
}

fn put64(buf: &mut [u8], off: usize, v: u64) {
    buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

pub fn build_frame(frame: &TrapFrame, s: &SigSetup) -> Option<SigBuilt> {
    let base = if s.use_alt { s.alt_sp + s.alt_size } else { frame.sp };
    let sp = base.checked_sub(FRAME_SIZE as u64)? & !0xF;

    let mut buf = vec![0u8; FRAME_SIZE];
    buf[..SI_SIZE].copy_from_slice(s.siginfo);
    let uc = &mut buf[UC_OFF..];
    put64(uc, UC_STACK, s.alt_sp);
    uc[UC_STACK + 8..UC_STACK + 12].copy_from_slice(&s.st_flags.to_le_bytes());
    put64(uc, UC_STACK + 16, s.alt_size);
    put64(uc, UC_SIGMASK, u64::from(s.saved_mask));
    put64(uc, SC_FAULT, 0);
    for i in 0..31 {
        put64(uc, SC_REGS + i * 8, frame.x[i]);
    }
    put64(uc, SC_SP, frame.sp);
    put64(uc, SC_PC, frame.pc);
    put64(uc, SC_PSTATE, frame.pstate);
    // __reserved stays zero: an immediate terminator record.

    Some(SigBuilt { sp, buf, info_addr: sp, uc_addr: sp + UC_OFF as u64 })
}

pub fn enter_handler(frame: &mut TrapFrame, s: &SigSetup, b: &SigBuilt) {
    // (FP/SIMD reset for the handler: with arch::fpu.)
    frame.x[0] = s.sig;
    frame.x[1] = b.info_addr;
    frame.x[2] = b.uc_addr;
    frame.x[30] = s.ret_addr;
    frame.pc = s.handler;
    frame.sp = b.sp;
}

/// `raw` is the whole frame read from `sigreturn_addr` (siginfo + ucontext).
pub fn restore(frame: &TrapFrame, raw: &[u8]) -> Option<(TrapFrame, u32)> {
    let uc = &raw[UC_OFF..UC_OFF + UC_SIZE];
    let rd = |off: usize| u64::from_le_bytes(uc[off..off + 8].try_into().unwrap());

    let mut saved = *frame;
    for i in 0..31 {
        saved.x[i] = rd(SC_REGS + i * 8);
    }
    saved.sp = rd(SC_SP);
    saved.pc = rd(SC_PC);
    if saved.pc < USER_BASE || saved.pc >= USER_END || saved.sp < USER_BASE || saved.sp >= USER_END {
        return None;
    }
    // EL0t, DAIF clear, only the condition flags from user memory.
    saved.pstate = rd(SC_PSTATE) & PSTATE_USER_MASK;
    Some((saved, rd(UC_SIGMASK) as u32))
}
