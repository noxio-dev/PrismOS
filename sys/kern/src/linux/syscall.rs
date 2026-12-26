
// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Linux x86-64 syscall dispatcher.
//
// This dispatcher speaks Linux ABI only.
// It never dispatches through the PrismOS syscall-number table.
//
// Linux x86-64 arguments:
//   arg0 = rdi
//   arg1 = rsi
//   arg2 = rdx
//   arg3 = r10
//   arg4 = r8
//   arg5 = r9
//
// Return:
//   rax = result or negative Linux errno.
//
// Unsupported calls return -ENOSYS.

use crate::arch::TrapFrame;
use crate::linux::user::fd;
use crate::user::fd::sys_open as prism_open;
use crate::linux::uapi::errno::ENOSYS;
use crate::user::{process, sysc};

const SYS_READ: u64 = 0;
const SYS_WRITE: u64 = 1;
const SYS_WRITEV: u64 = 20;
const SYS_OPEN: u64 = 2;
const SYS_MMAP: u64 = 9;
const SYS_MPROTECT: u64 = 10;
const SYS_MUNMAP: u64 = 11;
const SYS_BRK: u64 = 12;
const SYS_SCHED_YIELD: u64 = 24;
const SYS_NANOSLEEP: u64 = 35;
const SYS_GETPID: u64 = 39;
const SYS_GETTID: u64 = 186;
const SYS_CLOCK_GETTIME: u64 = 228;
const SYS_GETTIMEOFDAY: u64 = 96;
const SYS_UNAME: u64 = 63;
const SYS_GETCWD: u64 = 79;
const SYS_CHDIR: u64 = 80;
const SYS_GETPPID: u64 = 110;
const SYS_GETUID: u64 = 102;
const SYS_GETGID: u64 = 104;
const SYS_GETEUID: u64 = 107;
const SYS_GETEGID: u64 = 108;
const SYS_UMASK: u64 = 95;
const SYS_SETSID: u64 = 112;
const SYS_SETPGID: u64 = 109;
const SYS_GETPGID: u64 = 121;
const SYS_GETSID: u64 = 124;
const SYS_GETRLIMIT: u64 = 97;
const SYS_SETRLIMIT: u64 = 160;
const SYS_PRLIMIT64: u64 = 302;
const SYS_MLOCK: u64 = 149;
const SYS_MUNLOCK: u64 = 150;
const SYS_SCHED_GETAFFINITY: u64 = 204;
const SYS_SCHED_SETAFFINITY: u64 = 203;
const SYS_SETHOSTNAME: u64 = 170;
const SYS_SYNC: u64 = 162;
const SYS_ARCH_PRCTL: u64 = 158;
const SYS_SET_TID_ADDRESS: u64 = 218;
const SYS_EXIT: u64 = 60;
const SYS_EXIT_GROUP: u64 = 231;

/// Linux x86-64 syscall dispatcher.
pub extern "C" fn dispatch(frame: &mut TrapFrame) {
    let nr = frame.syscall_nr();

    let a0 = frame.arg(0);
    let a1 = frame.arg(1);
    let a2 = frame.arg(2);
    let a3 = frame.arg(3);
    let a4 = frame.arg(4);
    let a5 = frame.arg(5);

    let ret: i64 = match nr {
        SYS_READ => -(ENOSYS as i64),
        SYS_WRITE => fd::sys_write(a0, a1, a2),
        SYS_WRITEV => fd::sys_writev(a0, a1, a2),
        SYS_OPEN => prism_open(a0, a1, 0),
        SYS_MMAP => sysc::sys_mmap([
            a0, a1, a2, a3, a4, a5,
        ]),
        SYS_MPROTECT => sysc::sys_mprotect(
            a0,
            a1,
            a2,
        ),
        SYS_MUNMAP => sysc::sys_munmap(
            a0,
            a1,
        ),
        SYS_BRK => sysc::sys_brk(a0),
        SYS_GETPID => process::tgid() as i64,
        SYS_GETTID => process::getpid() as i64,
        SYS_GETPPID => sysc::sys_getppid(),
        SYS_GETUID => sysc::sys_getuid(),
        SYS_GETGID => sysc::sys_getgid(),
        SYS_GETEUID => crate::user::ident::sys_geteuid(),
        SYS_GETEGID => crate::user::ident::sys_getegid(),
        SYS_SCHED_YIELD => {
            process::yield_current();
            0
        }
        SYS_SCHED_GETAFFINITY => sysc::sys_sched_getaffinity(
            a0,
            a1,
            a2,
        ),
        SYS_SCHED_SETAFFINITY => sysc::sys_sched_setaffinity(
            a0,
            a1,
            a2,
        ),
        SYS_CHDIR => sysc::sys_chdir(a0),
        SYS_GETCWD => sysc::sys_getcwd(
            a0,
            a1,
        ),
        SYS_UMASK => sysc::sys_umask(a0),
        SYS_UNAME => sysc::sys_uname(a0),
        SYS_CLOCK_GETTIME => sysc::sys_clock_gettime(
            a0,
            a1,
        ),
        SYS_GETTIMEOFDAY => sysc::sys_gettimeofday(
            a0,
            a1,
        ),
        SYS_NANOSLEEP => sysc::sys_nanosleep(
            a0,
            a1,
        ),
        SYS_ARCH_PRCTL => sysc::sys_arch_prctl(
            a0,
            a1,
        ),
        SYS_GETRLIMIT => sysc::sys_getrlimit(
            a0,
            a1,
        ),
        SYS_SETRLIMIT => sysc::sys_setrlimit(
            a0,
            a1,
        ),
        SYS_PRLIMIT64 => sysc::sys_prlimit64(
            a0,
            a1,
            a2,
            a3,
        ),
        SYS_MLOCK => sysc::sys_mlock(
            a0,
            a1,
        ),
        SYS_MUNLOCK => sysc::sys_munlock(
            a0,
            a1,
        ),
        SYS_SETSID => sysc::sys_setsid(),
        SYS_SETPGID => sysc::sys_setpgid(
            a0,
            a1,
        ),
        SYS_GETPGID => sysc::sys_getpgid(a0),
        SYS_GETSID => sysc::sys_getsid(a0),
        SYS_SETHOSTNAME => sysc::sys_sethostname(
            a0,
            a1,
        ),
        SYS_SYNC => sysc::sys_sync(),
        SYS_SET_TID_ADDRESS => process::set_tid_address(a0),
        SYS_EXIT | SYS_EXIT_GROUP => {
            process::exit_current(
                process::Outcome::Exited(a0)
            )
        }

        // Not implemented
        _ => {
            crate::kprintln!(
                "Linux syscall {} not implemented",
                nr
            );

            -(ENOSYS as i64)
        }
    };

    frame.set_ret(ret as u64);

    // Deliver pending signals before returning to userspace.
    crate::user::signal::deliver(frame);
}
