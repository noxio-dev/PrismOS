// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Named pipes: mknodat (syscall 151) makes the node, open() connects to the
// pipe behind it.  The data path is the anonymous pipe's.
//
// All the openers of one FIFO share one `Pipe`, found by (mount, inode).  The
// table only holds weak references: the last close drops the pipe, and with
// it whatever was still buffered (POSIX).

use alloc::rc::{Rc, Weak};
use alloc::vec::Vec;
use core::cell::RefCell;
use core::ptr::addr_of_mut;

use super::{at, fs_errno, park_once, FileDesc, Kind, Pipe, EINTR, ENXIO, EPERM};
use crate::fs::vfs::{O_NONBLOCK, O_READ, O_WRITE};
use crate::user::process;
use crate::user::signal;
use crate::user::usermode::EINVAL;

type Key = (u32, u64);

/// Only touched in syscall / exit context (the kernel is not preemptible).
static mut FIFOS: Vec<(Key, Weak<RefCell<Pipe>>)> = Vec::new();

fn table() -> &'static mut Vec<(Key, Weak<RefCell<Pipe>>)> {
    // SAFETY: single CPU, no borrow is held across a park.
    unsafe { &mut *addr_of_mut!(FIFOS) }
}

/// The pipe of a FIFO is dropped: forget it and let go of the inode.
pub(super) fn gone(key: Key) {
    // Not by key: a node made since may have been given the same inode.
    table().retain(|(_, w)| w.strong_count() > 0);
    crate::fs::fsys::vfs().unhold(key);
}

/// Open the FIFO `key`.  POSIX: a reader waits for a writer and the other way
/// round; O_NONBLOCK makes the reader succeed at once and the writer fail with
/// ENXIO when nobody reads.  O_RDWR never waits (the Linux behaviour).
pub(super) fn open(key: Key, flags: u32) -> Result<Rc<FileDesc>, i64> {
    let found = table().iter().find(|(k, _)| *k == key).and_then(|(_, w)| w.upgrade());
    let pipe = match found {
        Some(p) => p,
        None => {
            let p = Rc::new(RefCell::new(Pipe::new(Some(key))));
            crate::fs::fsys::vfs().hold(key);
            table().push((key, Rc::downgrade(&p)));
            p
        }
    };
    let (r, w) = (flags & O_READ != 0, flags & O_WRITE != 0);
    let nonblock = flags & O_NONBLOCK != 0;
    if w && !r && nonblock && pipe.borrow().readers == 0 {
        return Err(-ENXIO);
    }
    let seen = {
        let mut p = pipe.borrow_mut();
        if r {
            p.readers += 1;
            p.r_opens += 1;
        }
        if w {
            p.writers += 1;
            p.w_opens += 1;
        }
        (p.r_opens, p.w_opens)
    };
    super::unix::notify();
    // From here on the description's Drop undoes the counts.
    let kind = match (r, w) {
        (true, true) => Kind::Fifo(pipe.clone()),
        (true, false) => Kind::PipeRead(pipe.clone()),
        _ => Kind::PipeWrite(pipe.clone()),
    };
    let desc = Rc::new(FileDesc::new(kind, flags));
    if r != w && !nonblock {
        loop {
            {
                // The peer may have come and gone while we were parked.
                let p = pipe.borrow();
                let met = if r { p.writers > 0 || p.w_opens != seen.1 } else { p.readers > 0 || p.r_opens != seen.0 };
                if met {
                    break;
                }
            }
            if signal::interrupt_pending() {
                return Err(-EINTR);
            }
            park_once();
        }
    }
    Ok(desc)
}

/// `mknodat(dirfd, path, mode, dev)`: regular files and FIFOs.  Device nodes
/// come from devfs only, sockets from bind(): -EPERM.
pub fn sys_mknodat(dirfd: u64, path_p: u64, mode: u64, _dev: u64) -> i64 {
    let abs = match at::user_path_at(dirfd, path_p) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let mask = process::current().map_or(0o022, |p| p.umask);
    let perm = (mode as u16 & 0o7777) & !mask;
    let vfs = crate::fs::fsys::vfs();
    let r = match mode & 0o170000 {
        0 | 0o100000 => vfs.create(&abs, perm),
        0o010000 => vfs.mkfifo(&abs, perm).map(|()| {
            // ext4 reuses the inode of an unlinked FIFO at once, even with
            // the old pipe still open: the new node must not meet it.
            if let Ok(key) = vfs.path_key(&abs) {
                table().retain(|(k, _)| *k != key);
            }
        }),
        0o020000 | 0o060000 | 0o140000 => return -EPERM,
        _ => return -EINVAL,
    };
    r.map_or_else(|e| -fs_errno(e), |_| 0)
}
