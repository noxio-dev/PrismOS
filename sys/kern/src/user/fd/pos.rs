// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Calls on an open file that leave its offset alone, and file locks:
//
//   147 pread(fd, buf, len, off)     148 pwrite(fd, buf, len, off)
//   149 fstatfs(fd, buf)             150 flock(fd, op)

use alloc::rc::Rc;
use alloc::vec::Vec;
use core::ptr::addr_of_mut;

use super::{
    bulk_buf, copy_in, copy_out, desc_of_or_errno, fs_errno, park_once, put_statfs, FileDesc, Kind, EAGAIN, EINTR,
    ESPIPE, MAX_RW_FILE,
};
use crate::fs::vfs::{FsError, O_READ, O_WRITE};
use crate::user::signal;
use crate::user::usermode::{EBADF, EFAULT, EINVAL};

/// The VFS slot of a descriptor, for the positional calls: only a file has
/// positions, everything else is -ESPIPE like on Linux.
fn slot_for(fd: u64, want: u32) -> Result<(Rc<FileDesc>, usize), i64> {
    let desc = desc_of_or_errno(fd)?;
    if desc.flags() & want == 0 {
        return Err(-EBADF);
    }
    let Kind::Vfs(slot) = &desc.kind else { return Err(-ESPIPE) };
    let slot = *slot;
    Ok((desc, slot))
}

pub fn sys_pread(fd: u64, buf: u64, len: u64, off: u64) -> i64 {
    if (off as i64) < 0 {
        return -EINVAL;
    }
    let (_desc, slot) = match slot_for(fd, O_READ) {
        Ok(s) => s,
        Err(e) => return e,
    };
    let len = len.min(MAX_RW_FILE as u64) as usize;
    if len == 0 {
        return 0;
    }
    let Some(mut chunk) = bulk_buf(len) else { return -12 }; // -ENOMEM
    let mut done = 0usize;
    while done < len {
        let n = (len - done).min(chunk.len());
        let got = match crate::fs::fsys::vfs().pread(slot, off + done as u64, &mut chunk[..n]) {
            Ok(0) => break,
            Ok(k) => k,
            Err(e) => return if done > 0 { done as i64 } else { -fs_errno(e) },
        };
        if !copy_out(buf, done, &chunk[..got]) {
            return if done > 0 { done as i64 } else { -EFAULT };
        }
        done += got;
        if super::breathe(done) {
            break;
        }
    }
    done as i64
}

pub fn sys_pwrite(fd: u64, buf: u64, len: u64, off: u64) -> i64 {
    if (off as i64) < 0 {
        return -EINVAL;
    }
    let (_desc, slot) = match slot_for(fd, O_WRITE) {
        Ok(s) => s,
        Err(e) => return e,
    };
    let len = len.min(MAX_RW_FILE as u64) as usize;
    if len == 0 {
        return 0;
    }
    let Some(mut chunk) = bulk_buf(len) else { return -12 }; // -ENOMEM
    let mut done = 0usize;
    while done < len {
        let n = (len - done).min(chunk.len());
        if !copy_in(buf, done, &mut chunk[..n]) {
            return if done > 0 { done as i64 } else { -EFAULT };
        }
        let put = match crate::fs::fsys::pwrite_behind(slot, off + done as u64, &chunk[..n]) {
            Ok(0) => return if done > 0 { done as i64 } else { -fs_errno(FsError::NoSpace) },
            Ok(k) => k,
            Err(e) => return if done > 0 { done as i64 } else { -fs_errno(e) },
        };
        done += put;
        if super::breathe(done) {
            break;
        }
    }
    done as i64
}

pub fn sys_fstatfs(fd: u64, buf: u64) -> i64 {
    let desc = match desc_of_or_errno(fd) {
        Ok(d) => d,
        Err(e) => return e,
    };
    let r = match &desc.kind {
        Kind::Vfs(slot) => crate::fs::fsys::vfs().statfs_fd(*slot),
        // A device node lives in /dev.
        _ => {
            let vfs = crate::fs::fsys::vfs();
            vfs.statfs("/dev").map(|s| (s, "devfs", true))
        }
    };
    match r {
        Ok((st, name, ro)) => put_statfs(buf, &st, name, ro),
        Err(e) => -fs_errno(e),
    }
}

// ------------------------------------------------------------------ flock

const LOCK_SH: u64 = 1;
const LOCK_EX: u64 = 2;
const LOCK_NB: u64 = 4;
const LOCK_UN: u64 = 8;
const EWOULDBLOCK: i64 = EAGAIN;

/// One held lock: the file (mount, inode) and the open file description that
/// owns it.  The owner is the description's address: `dup` and `fork` share
/// it, and its `Drop` releases the lock.
struct Lock {
    file: (u32, u64),
    owner: usize,
    exclusive: bool,
}

/// Only touched in syscall context (the kernel is not preemptible).
static mut LOCKS: Vec<Lock> = Vec::new();

fn locks() -> &'static mut Vec<Lock> {
    // SAFETY: single CPU, syscall / exit context only, no borrow is held
    // across a park.
    unsafe { &mut *addr_of_mut!(LOCKS) }
}

/// The last reference to a description is gone: so is its lock.
pub(super) fn release_owner(desc: &FileDesc) {
    let owner = desc as *const FileDesc as usize;
    let l = locks();
    if l.iter().any(|x| x.owner == owner) {
        l.retain(|x| x.owner != owner);
        super::unix::notify();
    }
}

/// `flock(fd, op)`: advisory whole-file locks, shared or exclusive.  The
/// owner is the open file description.  Converting a lock drops the old one
/// first, like Linux.
pub fn sys_flock(fd: u64, op: u64) -> i64 {
    let desc = match desc_of_or_errno(fd) {
        Ok(d) => d,
        Err(e) => return e,
    };
    let Kind::Vfs(slot) = &desc.kind else { return -EBADF };
    let file = match crate::fs::fsys::vfs().file_key(*slot) {
        Ok(k) => k,
        Err(e) => return -fs_errno(e),
    };
    let owner = &*desc as *const FileDesc as usize;
    let nonblock = op & LOCK_NB != 0;
    let exclusive = match op & !LOCK_NB {
        LOCK_SH => false,
        LOCK_EX => true,
        LOCK_UN => {
            release_owner(&desc);
            return 0;
        }
        _ => return -EINVAL,
    };
    if locks().iter().any(|l| l.owner == owner && l.exclusive == exclusive) {
        return 0; // already held this way
    }
    release_owner(&desc);
    loop {
        if !locks().iter().any(|l| l.file == file && (exclusive || l.exclusive)) {
            if locks().try_reserve(1).is_err() {
                return -12; // ENOMEM
            }
            locks().push(Lock { file, owner, exclusive });
            return 0;
        }
        if nonblock {
            return -EWOULDBLOCK;
        }
        if signal::interrupt_pending() {
            return -EINTR;
        }
        park_once();
    }
}
