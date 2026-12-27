// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// The table of POSIX record locks: ranges of a file held by a process.  No
// kernel dependency; tests/reclock_host.rs runs it on the host.

use alloc::vec::Vec;

/// Bytes `start..end` of `file`; `end` is u64::MAX for "to the end".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rec {
    pub file: (u32, u64),
    pub owner: usize,
    pub pid: u64,
    pub start: u64,
    pub end: u64,
    pub exclusive: bool,
}

/// `l_start` counted from `base`, and `l_len`: 0 is "to the end", a negative
/// one the bytes before the start.  None is EINVAL.
pub fn range(base: u64, start: i64, len: i64) -> Option<(u64, u64)> {
    let at = i64::try_from(base).ok()?.checked_add(start)?;
    let (a, b) = match len {
        0 => (at, None),
        l if l > 0 => (at, Some(at.checked_add(l)?)),
        l => (at.checked_add(l)?, Some(at)),
    };
    if a < 0 {
        return None;
    }
    Some((a as u64, b.map_or(u64::MAX, |b| b as u64)))
}

/// The first lock of somebody else that `want` cannot live with.
pub fn conflict(t: &[Rec], want: &Rec) -> Option<Rec> {
    t.iter()
        .filter(|r| r.file == want.file && r.owner != want.owner)
        .filter(|r| r.start < want.end && want.start < r.end)
        .filter(|r| r.exclusive || want.exclusive)
        .min_by_key(|r| r.start)
        .copied()
}

/// Give `want`'s range to its owner (`lock`), or take it back: what the owner
/// had there goes, a lock that sticks out keeps the rest, equal neighbours
/// become one.  False when memory is short; nothing has changed then.
pub fn set(t: &mut Vec<Rec>, want: &Rec, lock: bool) -> bool {
    // At most one lock is cut in two, and one is added.
    if t.try_reserve(2).is_err() {
        return false;
    }
    let mut new = *want;
    let mut tail = None;
    t.retain_mut(|r| {
        if r.file != want.file || r.owner != want.owner {
            return true;
        }
        if lock && r.exclusive == want.exclusive && r.start <= want.end && want.start <= r.end {
            new.start = new.start.min(r.start);
            new.end = new.end.max(r.end);
            return false;
        }
        if r.start >= want.end || want.start >= r.end {
            return true;
        }
        if r.end > want.end {
            tail = Some(Rec { start: want.end, ..*r });
        }
        r.end = want.start;
        r.start < r.end
    });
    t.extend(tail);
    if lock {
        t.push(new);
    }
    true
}
