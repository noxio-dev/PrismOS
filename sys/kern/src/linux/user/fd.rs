// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// The descriptor syscalls of the Linux layer -- Linux's fs/read_write.c
// as this kernel serves it.  For now write(2); read(0) is the next number
// of the plan's first batch and will live here too.
//
// This is the Linux implementation, not a wrapper around the PrismOS one
// (user/fd.rs keeps that ABI's own): the arguments are read from the trap
// frame once, validated once, here, against Linux's rules -- the
// MAX_RW_COUNT cap of include/linux/uio.h (a too large count is
// truncated, not refused), the order of vfs_write's checks (a bad fd is
// -EBADF before a count of 0 answers 0) -- and the number never reaches
// PrismOS's syscall layer: no conversion, no second pass, no cascade.
//
// What the two ABIs share is underneath: the kernel's base primitives.
// The per-process descriptor table (user/fd.rs), the byte movers that
// carry buffer pointers to the VFS slots, the console, the pipes and the
// devices, and the user-memory copies those do.  They behave the same for
// any ABI, so both implementations call them; their answers are already
// Linux's errno numbers, negated, exactly what this layer returns.

use crate::fs::vfs::O_WRITE;
use crate::linux::uapi::errno::{EBADF, EFAULT, EINVAL, ENOSPC};
use crate::user::fd::{copy_in, desc_of, Kind, CHUNK};
use crate::user::fd::{eventfd, inet, unix};
use crate::user::fd::{
    write_console, write_pipe, write_pty_master, write_pty_slave, write_random, write_serial, write_sink,
    write_vga, write_vfs,
};

/// One write moves at most MAX_RW_COUNT bytes (include/linux/uio.h):
/// Linux truncates the count, it does not refuse it.
const MAX_RW_COUNT: u64 = 0x7fff_f000;

/// `write(fd, buf, count)` (Linux x86-64 number 1): move `count` bytes
/// from the caller's buffer onto the descriptor.  Returns what moved, or
/// the failure as a negative errno: -EBADF when the number does not name
/// a descriptor open for writing, -EFAULT when the buffer is not readable,
/// and what the underlying primitive answered otherwise (a pipe's -EAGAIN
/// and the SIGPIPE rule included).
pub fn sys_write(fd: u64, buf: u64, count: u64) -> i64 {
    let count = count.min(MAX_RW_COUNT) as usize;
    // vfs_write's order: the descriptor first, its write mode next -- a
    // count of 0 answers 0 only once both passed.
    let Some(desc) = desc_of(fd as usize) else { return -(EBADF as i64) };
    if desc.flags() & O_WRITE == 0 {
        return -(EBADF as i64);
    }
    if count == 0 {
        return 0;
    }
    match &desc.kind {
        Kind::Vfs(slot) => write_vfs(*slot, buf, count),
        Kind::Console => write_console(buf, count),
        Kind::VgaTty | Kind::Vt(_) => write_vga(buf, count),
        Kind::Serial => write_serial(buf, count),
        Kind::PtyMaster(n) => write_pty_master(*n, buf, count),
        Kind::PtySlave(n) => write_pty_slave(*n, &desc, buf, count),
        // The sinks still validate the buffer (an unreadable pointer is
        // -EFAULT, like on any unix) before reporting success.
        Kind::DevNull | Kind::DevZero => write_sink(buf, count),
        Kind::DevRandom(_) => write_random(buf, count),
        // A DRM fd has no write(): commands go through ioctl (Linux: EINVAL).
        Kind::Drm(_) => -(EINVAL as i64),
        Kind::Evdev(f) => crate::input::write(f, buf, count),
        // /dev/full: the write no disk could make.
        Kind::DevFull => {
            let mut chunk = [0u8; CHUNK];
            if !copy_in(buf, 0, &mut chunk) {
                return -(EFAULT as i64);
            }
            -(ENOSPC as i64)
        }
        Kind::PipeWrite(p) => write_pipe(p, &desc, buf, count),
        Kind::PipeRead(_) => -(EBADF as i64),
        Kind::Unix(s) => unix::write(s, &desc, buf, count),
        Kind::Inet(s) => inet::write(s, &desc, buf, count),
        Kind::Epoll(_) => -(EINVAL as i64),
        Kind::EventFd(c) => eventfd::write(c, &desc, buf, count),
        Kind::TimerFd(_) => -(EINVAL as i64),  // a timerfd is read-only, like on Linux
        Kind::SignalFd(_) => -(EINVAL as i64), // so is a signalfd
    }
}
