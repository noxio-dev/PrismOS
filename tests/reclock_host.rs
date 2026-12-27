// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Host-side tests of fcntl's record lock table (sys/kern/src/user/fd/reclock_core.rs).
//
//   rustc --edition 2021 --test tests/reclock_host.rs -o /tmp/reclock_host && /tmp/reclock_host

extern crate alloc;
#[path = "../sys/kern/src/user/fd/reclock_core.rs"]
mod core_;
use core_::*;

fn rec(owner: usize, start: u64, end: u64, exclusive: bool) -> Rec {
    Rec { file: (1, 7), owner, pid: owner as u64, start, end, exclusive }
}

fn held(t: &[Rec], owner: usize) -> Vec<(u64, u64, bool)> {
    let mut v: Vec<_> = t.iter().filter(|r| r.owner == owner).map(|r| (r.start, r.end, r.exclusive)).collect();
    v.sort();
    v
}

#[test]
fn ranges() {
    assert_eq!(range(0, 10, 5), Some((10, 15)));
    assert_eq!(range(100, 0, 0), Some((100, u64::MAX)));
    assert_eq!(range(100, 0, -10), Some((90, 100)));
    assert_eq!(range(0, 5, -10), None);
    assert_eq!(range(0, -1, 0), None);
    assert_eq!(range(0, i64::MAX, 1), None);
}

#[test]
fn readers_share_writers_do_not() {
    let mut t = Vec::new();
    assert!(set(&mut t, &rec(1, 0, 10, false), true));
    assert_eq!(conflict(&t, &rec(2, 0, 10, false)), None);
    assert_eq!(conflict(&t, &rec(2, 9, 20, true)).unwrap().owner, 1);
    assert_eq!(conflict(&t, &rec(2, 10, 20, true)), None);
    assert_eq!(conflict(&t, &rec(1, 0, 10, true)), None);
    assert_eq!(conflict(&t, &Rec { file: (1, 8), ..rec(2, 0, 10, true) }), None);
}

#[test]
fn split_merge_convert() {
    let mut t = Vec::new();
    set(&mut t, &rec(1, 0, 30, true), true);
    set(&mut t, &rec(1, 10, 20, true), false);
    assert_eq!(held(&t, 1), [(0, 10, true), (20, 30, true)]);
    set(&mut t, &rec(1, 10, 20, true), true);
    assert_eq!(held(&t, 1), [(0, 30, true)]);
    set(&mut t, &rec(1, 10, 20, false), true);
    assert_eq!(held(&t, 1), [(0, 10, true), (10, 20, false), (20, 30, true)]);
    set(&mut t, &rec(1, 0, u64::MAX, false), false);
    assert!(t.is_empty());
}

/// Against a byte-by-byte model.
#[test]
fn model() {
    let mut t: Vec<Rec> = Vec::new();
    let mut m = [[0u8; 24]; 3];
    let mut x = 12345u32;
    let mut rnd = |n: u32| {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        x % n
    };
    for _ in 0..20000 {
        let o = rnd(3) as usize;
        let a = rnd(23) as usize;
        let b = a + 1 + rnd(24 - a as u32 - 1) as usize;
        let what = rnd(3) as u8; // 0 unlock, 1 read, 2 write
        let r = rec(o, a as u64, b as u64, what == 2);
        let clash = what > 0 && (0..3).any(|p| p != o && m[p][a..b].iter().any(|&h| h == 2 || h > 0 && what == 2));
        if what > 0 {
            assert_eq!(conflict(&t, &r).is_some(), clash);
        }
        if !clash {
            assert!(set(&mut t, &r, what > 0));
            m[o][a..b].fill(what);
        }
        for (p, bytes) in m.iter().enumerate() {
            for (i, &h) in bytes.iter().enumerate() {
                let hits: Vec<_> =
                    t.iter().filter(|r| r.owner == p && r.start <= i as u64 && (i as u64) < r.end).collect();
                assert!(hits.len() <= 1);
                assert_eq!(hits.first().map_or(0, |r| 1 + r.exclusive as u8), h);
            }
        }
    }
}
