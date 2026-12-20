// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// The Linux system call dispatcher (Linux: arch/x86/entry/common.c, cut
// down to what the layer implements).  One half of the kernel's syscall
// front -- the other is user/syscall.rs, for PrismOS's own ABI.  The
// hardware entry is shared (the `syscall` stub of user/usermode.rs);
// which world serves the call is not: the ABI of the running process
// picks the dispatcher (user/abi.rs, user/syscall.rs), and this one
// speaks only Linux.
//
// The ABI is Linux's own, as every program built against the x86-64
// psABI expects:
//
//   * the number in rax, the arguments where the System V call convention
//     put them: rdi, rsi, rdx, r10, r8, r9 (rcx and r11 are clobbered by
//     the `syscall` instruction itself);
//   * the answer back in rax: the value, or a small negative errno
//     (uapi/errno.rs) on failure -- never a PrismOS error shape;
//   * each number is served by the Linux layer's own implementation,
//     called directly: nothing converts, wraps or cascades into PrismOS's
//     system calls.  What the two worlds share are the kernel's base
//     primitives (the VFS, the memory manager, the process table), never
//     another ABI's syscall layer.
//
// Table (include/uapi/asm-generic/unistd.h): the plan's first batch is
// under way -- write (1), and the two exits a libc ends a program with.
// read (0) is the next number.
//
// An unknown number announces itself ("Syscall introuvable") and ends the
// program that made it: the layer never answers -ENOSYS and lets the
// caller carry on guessing.

use crate::arch::TrapFrame;
use crate::linux::user::fd;
use crate::user::process;

/// write(fd, buf, count).
const SYS_WRITE: u64 = 1;
/// exit(status): end the calling thread -- here the whole process, the
/// Linux side has no threads yet.
const SYS_EXIT: u64 = 60;
/// exit_group(status): end the whole thread group -- what a libc's exit()
/// actually issues.  One process-death primitive serves both numbers.
const SYS_EXIT_GROUP: u64 = 231;

/// The dispatcher: called from `crate::user::syscall::dispatch` (the ABI
/// fork) with the trap frame on the current process's kernel stack.  The
/// exits never return.
pub extern "C" fn dispatch(frame: &mut TrapFrame) {
    let ret: i64 = match frame.syscall_nr() {
        SYS_WRITE => fd::sys_write(frame.arg(0), frame.arg(1), frame.arg(2)),
        SYS_EXIT | SYS_EXIT_GROUP => {
            process::exit_current(process::Outcome::Exited(frame.arg(0)))
        }
        nr => {
            // Not in the table: say so, then stop the program (SIGSYS is
            // what a bad system call means on Linux; the shell reports it
            // as a death by signal 31).
            crate::kprintln!("Syscall introuvable ({})", nr);
            process::exit_current(process::Outcome::Signaled(31))
        }
    };
    frame.set_ret(ret as u64);
    // A pending signal goes out between the return value and the drop into
    // ring 3, like on the PrismOS side (same frame, same trampoline page).
    // A Linux program cannot install handlers yet, so delivery today is
    // the default actions only -- ^C ends the program, ignored signals are
    // not built into frames, nothing user-memory is touched.
    crate::user::signal::deliver(frame);
}
