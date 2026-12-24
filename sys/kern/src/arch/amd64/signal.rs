// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Signal frames, x86-64.  user/signal.rs decides *what* is delivered (which
// signal, masks, alternate stack) and writes the result to user memory; this
// module owns *how the frame looks*: the Linux x86-64 rt frame (return
// address, `ucontext_t`, `siginfo_t`), the registers saved in it, how the
// handler is entered, and how `sigreturn` reads it back.  Every port provides
// the same five items (see arch/README.md):
//
//   SIGRET_SIZE                  bytes `sigreturn` has to read
//   sigreturn_addr(frame)        where those bytes are in user memory
//   build_frame(frame, setup)    lay the frame out, None = no room
//   enter_handler(frame, ...)    point the trap frame at the handler
//   restore(frame, raw)          sigreturn: validated frame + mask
//
// The ucontext_t layout follows mlibc's x86-64 abi-bits/signal.h, field by
// field:
//
//   0    uc_flags      u64
//   8    uc_link       u64
//   16   uc_stack      { ss_sp u64, ss_flags i32 (+4 pad), ss_size u64 }
//   40   uc_mcontext   { gregs[23] u64, fpregs ptr u64, reserved[8] u64 }
//   296  uc_sigmask    128 bytes (1024-bit sigset_t; the first word is ours)
//   424  __fpregs_mem  512-byte FXSAVE image
//   936  __ssp         4 x u64
//   968  (end)

use alloc::boxed::Box;
use alloc::vec::Vec;

use super::fpu::FpuState;
use super::intr::IsrFrame as TrapFrame;
use crate::mem::vmm::{USER_BASE, USER_END};
use crate::user::signal::{SigBuilt, SigSetup, SI_SIZE};

const UC_SIZE: usize = 968;
const UC_STACK: usize = 16;
const UC_GREGS: usize = 40;
const UC_FPREGS_PTR: usize = UC_GREGS + 23 * 8; // 224
const UC_SIGMASK: usize = 296;
const UC_FPREGS_MEM: usize = 424;

// gregs indices (mlibc's REG_* order).
const REG_R8: usize = 0;
const REG_R9: usize = 1;
const REG_R10: usize = 2;
const REG_R11: usize = 3;
const REG_R12: usize = 4;
const REG_R13: usize = 5;
const REG_R14: usize = 6;
const REG_R15: usize = 7;
const REG_RDI: usize = 8;
const REG_RSI: usize = 9;
const REG_RBP: usize = 10;
const REG_RBX: usize = 11;
const REG_RDX: usize = 12;
const REG_RAX: usize = 13;
const REG_RCX: usize = 14;
const REG_RSP: usize = 15;
const REG_RIP: usize = 16;
const REG_EFL: usize = 17;
const REG_CSGSFS: usize = 18;
const REG_ERR: usize = 19;
const REG_TRAPNO: usize = 20;
const REG_OLDMASK: usize = 21;
const REG_CR2: usize = 22;

/// At the restorer / trampoline `rsp` points at the `ucontext_t` (the
/// handler's `ret` popped the return address right below it).
pub const SIGRET_SIZE: usize = UC_SIZE;

pub fn sigreturn_addr(frame: &TrapFrame) -> u64 {
    frame.rsp
}

/// Lay the frame out downward from the stack base (the alternate stack's top,
/// or the interrupted stack below the 128-byte red zone): siginfo, then the
/// ucontext, then the return address, so that the handler's entry rsp is
/// 8 mod 16 (the state right after a `call`) and the ucontext 16-aligned.
/// `None` when the address arithmetic runs out of address space.
pub fn build_frame(frame: &TrapFrame, s: &SigSetup) -> Option<SigBuilt> {
    let base = if s.use_alt { s.alt_sp + s.alt_size } else { frame.rsp.checked_sub(128)? };
    let info_addr = base.checked_sub(SI_SIZE as u64).map(|a| a & !0xF)?;
    let uc_addr = info_addr.checked_sub(UC_SIZE as u64).map(|a| a & !0xF)?;
    let sp = uc_addr.checked_sub(8)?;
    let end = info_addr + SI_SIZE as u64;

    // The live x87 / SSE registers still hold the interrupted program's
    // state (the kernel is soft-float): snapshot them for the frame.
    // On the heap, not the stack: FXSAVE / FXRSTOR #GP on an address that is
    // not 16-byte aligned, and the syscall entry path does not hand us the
    // ABI-aligned kernel stack a `repr(align(16))` local would rely on.
    let mut fp = Box::new(FpuState::new());
    // SAFETY: the FPU is enabled for user processes.
    unsafe { fp.save() };

    // The whole block in one buffer, [sp, end), padding included.
    let mut buf: Vec<u8> = Vec::new();
    buf.resize((end - sp) as usize, 0);
    let put64 = |buf: &mut Vec<u8>, addr: u64, v: u64| {
        let o = (addr - sp) as usize;
        buf[o..o + 8].copy_from_slice(&v.to_le_bytes());
    };
    put64(&mut buf, sp, s.ret_addr);
    let uc = |off: usize| uc_addr + off as u64;
    // uc_stack: what the program has configured, and whether it is on it.
    put64(&mut buf, uc(UC_STACK), s.alt_sp);
    {
        let o = (uc(UC_STACK + 8) - sp) as usize;
        buf[o..o + 4].copy_from_slice(&s.st_flags.to_le_bytes());
    }
    put64(&mut buf, uc(UC_STACK + 16), s.alt_size);
    // gregs
    let gregs: [(usize, u64); 23] = [
        (REG_R8, frame.r8),
        (REG_R9, frame.r9),
        (REG_R10, frame.r10),
        (REG_R11, frame.r11),
        (REG_R12, frame.r12),
        (REG_R13, frame.r13),
        (REG_R14, frame.r14),
        (REG_R15, frame.r15),
        (REG_RDI, frame.rdi),
        (REG_RSI, frame.rsi),
        (REG_RBP, frame.rbp),
        (REG_RBX, frame.rbx),
        (REG_RDX, frame.rdx),
        (REG_RAX, frame.rax),
        (REG_RCX, frame.rcx),
        (REG_RSP, frame.rsp),
        (REG_RIP, frame.rip),
        (REG_EFL, frame.rflags),
        (REG_CSGSFS, (frame.cs & 0xFFFF) | ((frame.ss & 0xFFFF) << 48)),
        (REG_ERR, frame.errcode),
        (REG_TRAPNO, frame.vector),
        (REG_OLDMASK, u64::from(s.saved_mask)),
        (REG_CR2, s.cr2),
    ];
    for (i, v) in gregs {
        put64(&mut buf, uc(UC_GREGS + i * 8), v);
    }
    put64(&mut buf, uc(UC_FPREGS_PTR), uc(UC_FPREGS_MEM));
    put64(&mut buf, uc(UC_SIGMASK), u64::from(s.saved_mask));
    {
        let o = (uc(UC_FPREGS_MEM) - sp) as usize;
        buf[o..o + 512].copy_from_slice(fp.as_bytes());
    }
    // siginfo_t
    {
        let o = (info_addr - sp) as usize;
        buf[o..o + SI_SIZE].copy_from_slice(s.siginfo);
    }
    Some(SigBuilt { sp, buf, info_addr, uc_addr })
}

/// Enter the handler like a call: rdi = signal, rsi / rdx = siginfo /
/// ucontext (only an SA_SIGINFO handler looks at them), rax = 0 (clobbered
/// by design), return address = restorer / trampoline (already on the stack).
/// The handler starts from a pristine FPU (the saved image is in the frame)
/// and with the direction flag clear, as the ABI promises.
pub fn enter_handler(frame: &mut TrapFrame, s: &SigSetup, b: &SigBuilt) {
    // SAFETY: the FPU is enabled for user processes.
    unsafe { Box::new(FpuState::new()).restore() };
    frame.rdi = s.sig;
    frame.rsi = b.info_addr;
    frame.rdx = b.uc_addr;
    frame.rax = 0;
    frame.rip = s.handler;
    frame.rsp = b.sp;
    frame.rflags &= !0x400; // DF
}

/// `sigreturn()`: the general registers, rip, rflags and rsp come from
/// `uc_mcontext.gregs` (the handler may have edited them), the mask from
/// `uc_sigmask`, the x87 / SSE state from `__fpregs_mem`.  `raw` is the
/// `ucontext_t` read from `sigreturn_addr`.  `None` = the handler smashed its
/// own context (or crafted one): the caller kills the process.  The FP state
/// is restored last, once nothing can fail any more.
pub fn restore(frame: &TrapFrame, uc: &[u8]) -> Option<(TrapFrame, u32)> {
    let rd = |off: usize| u64::from_le_bytes(uc[off..off + 8].try_into().unwrap());
    let g = |i: usize| rd(UC_GREGS + i * 8);

    // Start from the trap frame we are in (its vector / errcode bookkeeping
    // is as good as any) and overwrite what the context carries.
    let mut saved = *frame;
    saved.r8 = g(REG_R8);
    saved.r9 = g(REG_R9);
    saved.r10 = g(REG_R10);
    saved.r11 = g(REG_R11);
    saved.r12 = g(REG_R12);
    saved.r13 = g(REG_R13);
    saved.r14 = g(REG_R14);
    saved.r15 = g(REG_R15);
    saved.rdi = g(REG_RDI);
    saved.rsi = g(REG_RSI);
    saved.rbp = g(REG_RBP);
    saved.rbx = g(REG_RBX);
    saved.rdx = g(REG_RDX);
    saved.rax = g(REG_RAX);
    saved.rcx = g(REG_RCX);
    saved.rsp = g(REG_RSP);
    saved.rip = g(REG_RIP);
    saved.rflags = g(REG_EFL);
    if !sanitize_user_frame(&mut saved) {
        return None;
    }
    let saved_mask = rd(UC_SIGMASK) as u32;

    // FXRSTOR of the image the handler left (its MXCSR masked by `from_user`).
    let fp: &[u8; 512] = uc[UC_FPREGS_MEM..UC_FPREGS_MEM + 512].try_into().unwrap();
    // SAFETY: the FPU is enabled for user processes; the image is sanitized.
    unsafe { Box::new(FpuState::from_user(fp)).restore() };

    Some((saved, saved_mask))
}

/// Keep a user-supplied frame from smuggling privileged state in (it lives
/// in plain user memory: the handler could have rewritten it).  Ring 3
/// selectors, a user-space rip/rsp, IF forced on, sane flag bits only.
fn sanitize_user_frame(f: &mut TrapFrame) -> bool {
    if f.rip < USER_BASE || f.rip >= USER_END || f.rsp < USER_BASE || f.rsp >= USER_END {
        return false;
    }
    f.cs = super::usermode::USER_CS_RPL3;
    f.ss = super::usermode::USER_DS_RPL3;
    // Keep the arithmetic / status flags the code may care about, force IF
    // (a process hiding from the tick would starve the watchdog), drop TF,
    // NT, IOPL, AC, VM and the rest.
    const KEEP: u64 = 0xCD5; // CF PF AF ZF SF DF OF
    f.rflags = (f.rflags & KEEP) | 0x202;
    true
}
