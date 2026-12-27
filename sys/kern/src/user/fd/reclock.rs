// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// fcntl's record locks (F_GETLK, F_SETLK, F_SETLKW), what SQLite locks its
// databases with.  They belong to the process, that is to its descriptor
// table: `fork` does not hand them on, and closing ANY descriptor of a file
// drops the process's locks on it (POSIX).  They ignore flock's locks and are
// ignored by them, as on Linux.
//
// Two processes that wait for each other (EDEADLK) are not noticed; a signal
// ends the wait.

use alloc::rc::Rc;
use alloc::vec::Vec;
use core::ptr::addr_of_mut;

use super::reclock_core::{conflict, range, set, Rec};
use super::{copy_in, copy_out, fs_errno, park_once, FdInner, FileDesc, Kind, EAGAIN, EINTR};
use crate::fs::vfs::{Whence, O_READ, O_WRITE};
use crate::user::usermode::{EBADF, EFAULT, EINVAL};
use crate::user::{process, signal};

pub const F_GETLK: u64 = 5;
pub const F_SETLK: u64 = 6;
pub const F_SETLKW: u64 = 7;

const F_RDLCK: i16 = 0;
const F_WRLCK: i16 = 1;
const F_UNLCK: i16 = 2;

/// Only touched in syscall and exit context, like flock's table.
static mut RECS: Vec<Rec> = Vec::new();

fn recs() -> &'static mut Vec<Rec> {
    // SAFETY: single CPU, the kernel is not preemptible, no borrow is held
    // across a park.
    unsafe { &mut *addr_of_mut!(RECS) }
}

fn drop_where(gone: impl Fn(&Rec) -> bool) {
    let t = recs();
    if t.iter().any(&gone) {
        t.retain(|r| !gone(r));
        super::unix::notify();
    }
}

/// A table lets go of `desc`: its locks on that file end.
pub(super) fn closed(table: &FdInner, desc: &FileDesc) {
    let owner = table as *const FdInner as usize;
    if !recs().iter().any(|r| r.owner == owner) {
        return;
    }
    let Kind::Vfs(slot) = &desc.kind else { return };
    if let Ok(file) = crate::fs::fsys::vfs().file_key(*slot) {
        drop_where(|r| r.owner == owner && r.file == file);
    }
}

/// The table is emptied (death) or gone.
pub(super) fn table_gone(table: &FdInner) {
    let owner = table as *const FdInner as usize;
    drop_where(|r| r.owner == owner);
}

/// struct flock: l_type 0, l_whence 2, l_start 8, l_len 16, l_pid 24.
pub(super) fn fcntl(desc: &Rc<FileDesc>, cmd: u64, arg: u64) -> i64 {
    let mut b = [0u8; 32];
    if !copy_in(arg, 0, &mut b) {
        return -EFAULT;
    }
    let short = |i: usize| i16::from_le_bytes([b[i], b[i + 1]]);
    let long = |i: usize| i64::from_le_bytes(b[i..i + 8].try_into().unwrap());
    let (kind, whence, start, len) = (short(0), short(2), long(8), long(16));
    let Kind::Vfs(slot) = &desc.kind else { return -EINVAL };
    let vfs = crate::fs::fsys::vfs();
    let base = match whence {
        0 => Ok(0),
        1 => vfs.seek(*slot, Whence::Cur(0)),
        2 => vfs.seek(*slot, Whence::Cur(0)).and_then(|at| {
            let end = vfs.seek(*slot, Whence::End(0));
            vfs.seek(*slot, Whence::Set(at))?;
            end
        }),
        _ => return -EINVAL,
    };
    let (base, file) = match (base, vfs.file_key(*slot)) {
        (Ok(b), Ok(f)) => (b, f),
        (Err(e), _) | (_, Err(e)) => return -fs_errno(e),
    };
    let Some((start, end)) = range(base, start, len) else { return -EINVAL };
    let access = match kind {
        F_RDLCK => O_READ,
        F_WRLCK => O_WRITE,
        F_UNLCK if cmd != F_GETLK => 0,
        _ => return -EINVAL,
    };
    if cmd != F_GETLK && access != 0 && desc.flags() & access == 0 {
        return -EBADF;
    }
    let owner = {
        let Some(cur) = process::current() else { return -EFAULT };
        &*cur.fds as *const FdInner as usize
    };
    let want = Rec { file, owner, pid: process::tgid() as u64, start, end, exclusive: kind == F_WRLCK };

    if cmd == F_GETLK {
        match conflict(recs(), &want) {
            None => b[0..2].copy_from_slice(&F_UNLCK.to_le_bytes()),
            Some(r) => {
                let len = if r.end == u64::MAX { 0 } else { r.end - r.start };
                b[0..2].copy_from_slice(&(if r.exclusive { F_WRLCK } else { F_RDLCK }).to_le_bytes());
                b[2..4].copy_from_slice(&0i16.to_le_bytes());
                b[8..16].copy_from_slice(&r.start.to_le_bytes());
                b[16..24].copy_from_slice(&len.to_le_bytes());
                b[24..28].copy_from_slice(&(r.pid as u32).to_le_bytes());
            }
        }
        return if copy_out(arg, 0, &b) { 0 } else { -EFAULT };
    }
    while kind != F_UNLCK && conflict(recs(), &want).is_some() {
        if cmd == F_SETLK {
            return -EAGAIN;
        }
        if signal::interrupt_pending() {
            return -EINTR;
        }
        park_once();
    }
    if !set(recs(), &want, kind != F_UNLCK) {
        return -37; // ENOLCK
    }
    // An unlock, or a write lock turned into a read lock, may free a waiter.
    if kind != F_WRLCK {
        super::unix::notify();
    }
    0
}
