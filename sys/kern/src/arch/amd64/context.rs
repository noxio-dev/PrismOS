// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Kernel context switch.  Every port provides this module with the same
// names (see arch/README.md):
//
//   SavedCtx            the callee-saved state of a suspended kernel context
//   SavedCtx::ZERO      an empty context (the boot context's initial value)
//   SavedCtx::new_on_stack(top)
//                       a context that, when first switched to, starts in
//                       `user::process::proc_start` on the kernel stack whose
//                       (exclusive) top is `top`, interrupts masked
//   switch_ctx(cur, next)  save into `cur`, resume `next`
//
// x86-64: callee-saved registers + RSP + RFLAGS, the classic cooperative
// switch; the new-context return address is planted on the stack.

use core::arch::naked_asm;

/// Kernel context saved by the context switch: the callee-saved registers,
/// the stack pointer (pointing at the saved return address, setjmp style)
/// and RFLAGS.  Layout consumed by the naked `switch_ctx` -- keep in sync.
#[repr(C)]
pub struct SavedCtx {
    rsp: u64,    // 0
    rbx: u64,    // 8
    rbp: u64,    // 16
    r12: u64,    // 24
    r13: u64,    // 32
    r14: u64,    // 40
    r15: u64,    // 48
    rflags: u64, // 56
}

impl SavedCtx {
    pub const ZERO: SavedCtx = SavedCtx {
        rsp: 0,
        rbx: 0,
        rbp: 0,
        r12: 0,
        r13: 0,
        r14: 0,
        r15: 0,
        rflags: 2, // IF clear: a new process starts with interrupts masked
    };

    /// A context whose first switch lands on the trampoline through the
    /// saved return address slot, with rflags = 2 (interrupts masked until
    /// ring 3).
    ///
    /// # Safety
    /// `top` is the exclusive top of a freshly allocated, writable kernel
    /// stack owned by the caller.
    pub unsafe fn new_on_stack(top: u64) -> SavedCtx {
        *(top as *mut u64).wrapping_sub(1) = proc_trampoline as usize as u64;
        SavedCtx { rsp: top - 8, ..SavedCtx::ZERO }
    }
}

/// The context switch.  Saves the callee-saved registers, RFLAGS and RSP of
/// the *current* CPU state into `cur`, loads those of `next`, and returns
/// into `next`'s saved stack.  The `rsp` slots point at a saved return
/// address (setjmp/longjmp style); for a never-run process it is the
/// trampoline address planted at spawn time.
///
/// rdi = `cur` (saved into), rsi = `next` (restored from).
///
/// # Safety
/// Interrupts must be masked; both contexts must stay valid for the whole
/// switch (the process table / MAIN own them); `cur` and `next` must differ.
#[unsafe(naked)]
pub unsafe extern "C" fn switch_ctx(cur: *mut SavedCtx, next: *const SavedCtx) {
    naked_asm!(
        "pushfq",
        "pop rax",
        "mov [rdi + 56], rax",   // rflags of the outgoing context
        "mov [rdi + 8], rbx",
        "mov [rdi + 16], rbp",
        "mov [rdi + 24], r12",
        "mov [rdi + 32], r13",
        "mov [rdi + 40], r14",
        "mov [rdi + 48], r15",
        "mov [rdi], rsp",        // points at the return address of this call
        "mov rbx, [rsi + 8]",
        "mov rbp, [rsi + 16]",
        "mov r12, [rsi + 24]",
        "mov r13, [rsi + 32]",
        "mov r14, [rsi + 40]",
        "mov r15, [rsi + 48]",
        "push qword ptr [rsi + 56]",
        "popfq",                 // restored context had IF clear (invariant)
        "mov rsp, [rsi]",        // onto the incoming stack, at its saved ret addr
        "ret",
    );
}

/// First instruction of a freshly switched-to process: the return address
/// planted at spawn time.  Runs on the process's own kernel stack with the
/// callee-saved registers still zero; `CURRENT` and the CPU state (CR3,
/// RSP0, gs:[0]) were already published by the switcher.
#[unsafe(naked)]
unsafe extern "C" fn proc_trampoline() {
    naked_asm!(
        "call {start}",
        "ud2",                   // proc_start never returns
        start = sym crate::user::process::proc_start,
    );
}
