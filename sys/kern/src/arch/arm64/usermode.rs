// SPDX-License-Identifier: GPL-3.0-or-later
// EL0 state and exception return helpers for AArch64.

use core::arch::asm;
use super::frame::Arm64Frame;

pub use crate::user::usermode::{Outcome, Prog};
pub const USER_CS_RPL3: u16 = 0;
pub const USER_DS_RPL3: u16 = 0;
pub const PROGRAMS: &[Prog] = &[];

static mut KSTACK_TOP: u64 = 0;
pub fn init() { super::fpu::init_cpu(); }
pub fn ready() -> bool { true }
pub fn set_kstack_top(top: u64) { unsafe { KSTACK_TOP = top }; }
pub fn set_user_thread(fs: u64, gs: u64) {
    unsafe { asm!("msr tpidr_el0, {v}", v = in(reg) fs, options(nomem, nostack)); }
    set_user_gs_base(gs);
}
pub fn set_fs_base(v: u64) { unsafe { asm!("msr tpidr_el0, {v}", v = in(reg) v, options(nomem, nostack)); } }
pub fn set_user_gs_base(v: u64) { unsafe { asm!("msr tpidrro_el0, {v}", v = in(reg) v, options(nomem, nostack)); } }
pub unsafe fn set_gs_for_cpu(_cpu: usize) {}

pub fn user_frame(pc: u64, sp: u64) -> Arm64Frame {
    let mut f = Arm64Frame::zeroed();
    f.pc = pc;
    f.sp = sp;
    f.pstate = 0; // EL0t, interrupts unmasked on eret.
    f
}

/// Enter EL0 using a prepared exception frame. Requires a valid user mapping.
pub unsafe fn iretq_to_user(frame: *mut Arm64Frame) -> ! {
    let f = unsafe { &*frame };
    unsafe {
        asm!("msr sp_el0, {sp}", "msr elr_el1, {pc}", "msr spsr_el1, {ps}", "isb", "eret",
             sp = in(reg) f.sp, pc = in(reg) f.pc, ps = in(reg) f.pstate,
             options(noreturn));
    }
}

pub const EFAULT: i64 = 14;
pub const ENOSYS: i64 = 38;
