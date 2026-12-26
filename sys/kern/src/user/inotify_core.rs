// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// inotify, the pure part: the watches of one instance, its event queue and
// the record read(2) hands out.  No kernel types in here, so
// tests/inotify_host.rs runs it on the host behind the real VFS.
//
// A watch belongs to an inode (mount id, inode number), not to a path.  An
// event names the inode it happened to; when that inode is a directory and
// the event is about one of its entries, it carries the entry's name.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::vec::Vec;

pub type Key = (u32, u64);

pub const IN_ACCESS: u32 = 0x1;
pub const IN_MODIFY: u32 = 0x2;
pub const IN_ATTRIB: u32 = 0x4;
pub const IN_CLOSE_WRITE: u32 = 0x8;
pub const IN_CLOSE_NOWRITE: u32 = 0x10;
pub const IN_OPEN: u32 = 0x20;
pub const IN_MOVED_FROM: u32 = 0x40;
pub const IN_MOVED_TO: u32 = 0x80;
pub const IN_CREATE: u32 = 0x100;
pub const IN_DELETE: u32 = 0x200;
pub const IN_DELETE_SELF: u32 = 0x400;
pub const IN_MOVE_SELF: u32 = 0x800;
pub const IN_ALL_EVENTS: u32 = 0xFFF;
pub const IN_UNMOUNT: u32 = 0x2000;
pub const IN_Q_OVERFLOW: u32 = 0x4000;
pub const IN_IGNORED: u32 = 0x8000;
pub const IN_ONLYDIR: u32 = 0x0100_0000;
pub const IN_DONT_FOLLOW: u32 = 0x0200_0000;
pub const IN_EXCL_UNLINK: u32 = 0x0400_0000;
pub const IN_MASK_CREATE: u32 = 0x1000_0000;
pub const IN_MASK_ADD: u32 = 0x2000_0000;
pub const IN_ISDIR: u32 = 0x4000_0000;
pub const IN_ONESHOT: u32 = 0x8000_0000;

pub const EEXIST: i64 = 17;
pub const EINVAL: i64 = 22;
pub const ENOSPC: i64 = 28;

/// Events one instance holds before it drops the next ones (Linux's default).
pub const MAX_QUEUED: usize = 16384;
/// Watches per instance.
pub const MAX_WATCHES: usize = 65536;
/// Size of `struct inotify_event` without its name.
pub const HEADER: usize = 16;

struct Watch {
    wd: i32,
    mask: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub wd: i32,
    pub mask: u32,
    pub cookie: u32,
    pub name: String,
}

impl Event {
    /// Bytes of the name field: NUL-terminated, padded so that the next
    /// record is aligned; 0 without a name.
    fn name_len(&self) -> usize {
        if self.name.is_empty() {
            0
        } else {
            (self.name.len() + 1).next_multiple_of(HEADER)
        }
    }

    pub fn size(&self) -> usize {
        HEADER + self.name_len()
    }

    fn put(&self, out: &mut Vec<u8>) {
        let len = self.name_len();
        let end = out.len() + HEADER + len;
        out.extend_from_slice(&self.wd.to_le_bytes());
        out.extend_from_slice(&self.mask.to_le_bytes());
        out.extend_from_slice(&self.cookie.to_le_bytes());
        out.extend_from_slice(&(len as u32).to_le_bytes());
        out.extend_from_slice(self.name.as_bytes());
        out.resize(end, 0);
    }
}

pub struct Group {
    watches: BTreeMap<Key, Watch>,
    by_wd: BTreeMap<i32, Key>,
    queue: VecDeque<Event>,
    next_wd: i32,
}

impl Group {
    pub const fn new() -> Group {
        Group { watches: BTreeMap::new(), by_wd: BTreeMap::new(), queue: VecDeque::new(), next_wd: 1 }
    }

    /// Watch `key`, or change what is watched of it: the watch descriptor.
    pub fn add(&mut self, key: Key, mask: u32) -> Result<i32, i64> {
        if mask & IN_ALL_EVENTS == 0 || mask & IN_MASK_ADD != 0 && mask & IN_MASK_CREATE != 0 {
            return Err(-EINVAL);
        }
        let keep = mask & (IN_ALL_EVENTS | IN_ONESHOT);
        if let Some(w) = self.watches.get_mut(&key) {
            if mask & IN_MASK_CREATE != 0 {
                return Err(-EEXIST);
            }
            w.mask = if mask & IN_MASK_ADD != 0 { w.mask | keep } else { keep };
            return Ok(w.wd);
        }
        if self.watches.len() >= MAX_WATCHES || self.next_wd == i32::MAX {
            return Err(-ENOSPC);
        }
        let wd = self.next_wd;
        self.next_wd += 1;
        self.watches.insert(key, Watch { wd, mask: keep });
        self.by_wd.insert(wd, key);
        Ok(wd)
    }

    /// Drop the watch `wd`; its last event is IN_IGNORED.
    pub fn remove(&mut self, wd: i32) -> Result<(), i64> {
        let key = self.by_wd.remove(&wd).ok_or(-EINVAL)?;
        self.watches.remove(&key);
        self.push(Event { wd, mask: IN_IGNORED, cookie: 0, name: String::new() });
        Ok(())
    }

    /// Something happened to `key`.  True when it was queued.
    pub fn event(&mut self, key: Key, mask: u32, cookie: u32, name: &str) -> bool {
        let Some(w) = self.watches.get(&key) else { return false };
        let (wd, wanted) = (w.wd, w.mask);
        let gone = mask & IN_DELETE_SELF != 0;
        let hit = mask & wanted & IN_ALL_EVENTS != 0;
        if hit {
            // Linux does not say IN_ISDIR of the watched inode's own end.
            let own = mask & (IN_DELETE_SELF | IN_MOVE_SELF) != 0;
            let mask = if own { mask & !IN_ISDIR } else { mask };
            self.push(Event { wd, mask, cookie, name: String::from(name) });
        }
        if gone || hit && wanted & IN_ONESHOT != 0 {
            let _ = self.remove(wd);
            return true;
        }
        hit
    }

    /// The file system `mount` is gone, and every watch on it.
    pub fn unmounted(&mut self, mount: u32) -> bool {
        let wds: Vec<i32> = self.watches.range((mount, 0)..=(mount, u64::MAX)).map(|(_, w)| w.wd).collect();
        for &wd in &wds {
            self.push(Event { wd, mask: IN_UNMOUNT, cookie: 0, name: String::new() });
            let _ = self.remove(wd);
        }
        !wds.is_empty()
    }

    fn push(&mut self, e: Event) {
        // The same event twice in a row is one event.
        if self.queue.back() == Some(&e) {
            return;
        }
        if self.queue.len() >= MAX_QUEUED {
            let over = Event { wd: -1, mask: IN_Q_OVERFLOW, cookie: 0, name: String::new() };
            if self.queue.back() != Some(&over) {
                self.queue.push_back(over);
            }
            return;
        }
        self.queue.push_back(e);
    }

    pub fn readable(&self) -> bool {
        !self.queue.is_empty()
    }

    /// Bytes a big enough read would return (FIONREAD).
    pub fn pending_bytes(&self) -> usize {
        self.queue.iter().map(Event::size).sum()
    }

    /// The records that fit in `max` bytes, and how many they are; they stay
    /// queued until `consume`.  Err(EINVAL) when not even the first one fits.
    pub fn peek(&self, max: usize) -> Result<(Vec<u8>, usize), i64> {
        let mut out = Vec::new();
        let mut n = 0;
        for e in &self.queue {
            if out.len() + e.size() > max {
                if n == 0 {
                    return Err(-EINVAL);
                }
                break;
            }
            e.put(&mut out);
            n += 1;
        }
        Ok((out, n))
    }

    pub fn consume(&mut self, n: usize) {
        self.queue.drain(..n.min(self.queue.len()));
    }
}
