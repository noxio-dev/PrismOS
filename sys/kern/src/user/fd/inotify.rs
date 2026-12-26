// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// inotify: the syscall half (watches and queue are user/inotify_core.rs, host
// tested by tests/inotify_host.rs).
//
//   167 inotify_init1(flags)               IN_NONBLOCK | IN_CLOEXEC
//   168 inotify_add_watch(fd, path, mask)
//   169 inotify_rm_watch(fd, wd)
//
// The VFS announces what it does (fs/vfs.rs, "change notification") while at
// least one instance exists.  What does not go through it is not seen, like
// on Linux: stores through a MAP_SHARED mapping, /proc and /sys.

use alloc::rc::{Rc, Weak};
use alloc::vec::Vec;
use core::cell::RefCell;

use super::{copy_out, desc_of_or_errno, fs_errno, park_once, unix, user_path, FileDesc, Kind};
use super::{EAGAIN, EINTR, EMFILE, ENOTTY};
use crate::fs::vfs::{self, O_NONBLOCK, O_READ};
use crate::hw::hal::Global;
use crate::user::inotify_core::*;
use crate::user::process;
use crate::user::signal;
use crate::user::usermode::EFAULT;

/// Both spellings of O_NONBLOCK / O_CLOEXEC, see eventfd.rs.
const NONBLOCK: u64 = 0o4000 | 0o100;
const CLOEXEC: u64 = 0o2000000 | 0o200;
const FIONREAD: u64 = 0x541B;

pub(crate) type Instance = Rc<RefCell<Group>>;

/// Every instance, for `dispatch`.  Interrupts masked, one CPU.
static GROUPS: Global<Vec<Weak<RefCell<Group>>>> = Global::new(Vec::new());

/// The VFS hook.
fn dispatch(e: &vfs::Change) {
    // SAFETY: syscall context, single CPU; nothing below parks or re-enters.
    let groups = unsafe { GROUPS.get() };
    let before = groups.len();
    groups.retain(|g| g.strong_count() > 0);
    if groups.is_empty() && before != 0 {
        vfs::set_change_hook(None);
    }
    let mut woke = false;
    for g in groups.iter().filter_map(Weak::upgrade) {
        let mut g = g.borrow_mut();
        woke |= if e.mask & IN_UNMOUNT != 0 { g.unmounted(e.key.0) } else { g.event(e.key, e.mask, e.cookie, e.name) };
    }
    if woke {
        unix::notify();
    }
}

/// `inotify_init1(flags)` (167).
pub fn sys_inotify_init1(flags: u64) -> i64 {
    if flags & !(NONBLOCK | CLOEXEC) != 0 {
        return -EINVAL;
    }
    let f = if flags & NONBLOCK != 0 { O_READ | O_NONBLOCK } else { O_READ };
    let g: Instance = Rc::new(RefCell::new(Group::new()));
    let weak = Rc::downgrade(&g);
    let d = Rc::new(FileDesc::new(Kind::Inotify(g), f));
    let Some(cur) = process::current() else { return -EFAULT };
    let Some(fd) = cur.fds.install(d, flags & CLOEXEC != 0) else { return -EMFILE };
    // SAFETY: as in `dispatch`.
    unsafe { GROUPS.get() }.push(weak);
    vfs::set_change_hook(Some(dispatch));
    fd as i64
}

fn instance_of(fd: u64) -> Result<Instance, i64> {
    match &desc_of_or_errno(fd)?.kind {
        Kind::Inotify(g) => Ok(g.clone()),
        _ => Err(-EINVAL),
    }
}

/// `inotify_add_watch(fd, path, mask)` (168): the watch descriptor.
pub fn sys_inotify_add_watch(fd: u64, path_p: u64, mask: u64) -> i64 {
    let mask = mask as u32;
    let add = || -> Result<i32, i64> {
        let g = instance_of(fd)?;
        let path = user_path(path_p)?;
        let key = crate::fs::fsys::vfs()
            .watch_key(&path, mask & IN_DONT_FOLLOW == 0, mask & IN_ONLYDIR != 0)
            .map_err(|e| -fs_errno(e))?;
        let r = g.borrow_mut().add(key, mask);
        r
    };
    add().map_or_else(|e| e, i64::from)
}

/// `inotify_rm_watch(fd, wd)` (169).
pub fn sys_inotify_rm_watch(fd: u64, wd: u64) -> i64 {
    let r = instance_of(fd).and_then(|g| g.borrow_mut().remove(wd as i32));
    unix::notify(); // IN_IGNORED
    r.map_or_else(|e| e, |_| 0)
}

pub(super) fn ready(g: &Instance) -> bool {
    g.borrow().readable()
}

pub(super) fn ioctl(g: &Instance, req: u64, arg: u64) -> i64 {
    if req != FIONREAD {
        return -ENOTTY;
    }
    let n = g.borrow().pending_bytes() as i32;
    if copy_out(arg, 0, &n.to_le_bytes()) { 0 } else { -EFAULT }
}

/// `read(2)`: whole records, as many as are queued and fit.  Parks until
/// there is one, unless O_NONBLOCK.
pub(super) fn read(g: &Instance, desc: &Rc<FileDesc>, buf: u64, len: usize) -> i64 {
    loop {
        let got = g.borrow().peek(len);
        match got {
            Err(e) => return e,
            Ok((bytes, n)) if n > 0 => {
                if !copy_out(buf, 0, &bytes) {
                    return -EFAULT;
                }
                g.borrow_mut().consume(n);
                return bytes.len() as i64;
            }
            Ok(_) => {}
        }
        if desc.flags() & O_NONBLOCK != 0 {
            return -EAGAIN;
        }
        if signal::interrupt_pending() {
            return -EINTR;
        }
        park_once();
    }
}
