// SPDX-License-Identifier: GPL-3.0-or-later
// Kernel context switch for AArch64: preserve the ABI callee-saved set and SP.

use core::arch::global_asm;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SavedCtx {
    sp: u64,
    x19_x30: [u64; 12],
}

impl SavedCtx {
    pub const ZERO: SavedCtx = SavedCtx { sp: 0, x19_x30: [0; 12] };

    /// # Safety
    /// `top` must point to the top of a writable, owned kernel stack.
    pub unsafe fn new_on_stack(top: u64) -> SavedCtx {
        let mut ctx = SavedCtx { sp: top & !15, ..SavedCtx::ZERO };
        ctx.x19_x30[11] = crate::user::process::proc_start as usize as u64;
        ctx
    }
}

global_asm!(r#"
    .text
    .global arm64_switch_ctx
    .type arm64_switch_ctx, %function
arm64_switch_ctx:
    stp x19, x20, [x0, #8]
    stp x21, x22, [x0, #24]
    stp x23, x24, [x0, #40]
    stp x25, x26, [x0, #56]
    stp x27, x28, [x0, #72]
    stp x29, x30, [x0, #88]
    mov x9, sp
    str x9, [x0]
    ldr x9, [x1]
    ldp x19, x20, [x1, #8]
    ldp x21, x22, [x1, #24]
    ldp x23, x24, [x1, #40]
    ldp x25, x26, [x1, #56]
    ldp x27, x28, [x1, #72]
    ldp x29, x30, [x1, #88]
    mov sp, x9
    ret
    .size arm64_switch_ctx, .-arm64_switch_ctx
"#);

unsafe extern "C" {
    fn arm64_switch_ctx(cur: *mut SavedCtx, next: *const SavedCtx);
}

/// # Safety
/// Interrupts must be masked and both contexts must remain live.
pub unsafe fn switch_ctx(cur: *mut SavedCtx, next: *const SavedCtx) {
    arm64_switch_ctx(cur, next)
}
