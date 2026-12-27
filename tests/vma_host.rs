// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Host-side tests of the reservation list (sys/kern/src/mem/vma.rs), compiled
// unchanged, against a page-by-page model of the same operations.
//
//   rustc --edition 2021 -O --test tests/vma_host.rs -o build/vma_host && build/vma_host

extern crate alloc;

#[allow(dead_code)]
#[path = "../sys/kern/src/mem/vma.rs"]
mod vma;

use vma::*;

const P: u64 = 4096;
const PAGES: u64 = 96;

type Page = Option<(bool, bool, bool, VmaKind)>;

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

fn region(start: u64, end: u64, w: bool) -> Vma {
    Vma { start: start * P, end: end * P, w, x: false, locked: false, kind: VmaKind::Anon }
}

fn same(list: &VmaList, model: &[Page]) {
    let mut last = 0;
    for v in list.iter() {
        assert!(v.start < v.end && v.start >= last, "sorted, disjoint, not empty");
        last = v.end;
    }
    for (i, want) in model.iter().enumerate() {
        for addr in [i as u64 * P, i as u64 * P + P - 1] {
            assert_eq!(list.find(addr).map(|v| (v.w, v.x, v.locked, v.kind)), *want, "page {i}");
        }
    }
    assert_eq!(list.reserved_pages(), model.iter().flatten().count() as u64);
    assert_eq!(list.is_empty(), model.iter().all(|p| p.is_none()));
}

#[test]
fn like_a_page_by_page_model() {
    for seed in 1..=60u64 {
        let mut rng = Rng(seed * 0x9E37_79B9_7F4A_7C15);
        let (mut list, mut model) = (VmaList::new(), vec![None; PAGES as usize]);
        for _ in 0..400 {
            let start = rng.below(PAGES);
            let end = (start + 1 + rng.below(12)).min(PAGES);
            let pages = start as usize..end as usize;
            match rng.below(5) {
                0 | 1 => {
                    let w = rng.below(2) == 0;
                    list.insert(region(start, end, w));
                    model[pages.clone()].fill(Some((w, false, false, VmaKind::Anon)));
                }
                2 | 3 => {
                    list.remove_range(start * P, end * P);
                    model[pages.clone()].fill(None);
                }
                _ => {
                    list.set_prot(start * P, end * P, true, false, true);
                    for p in model[pages.clone()].iter_mut().flatten() {
                        *p = (true, false, p.2, VmaKind::None);
                    }
                }
            }
            same(&list, &model);
            let (s, e) = (rng.below(PAGES), rng.below(PAGES) + 1);
            if s < e {
                let there = &model[s as usize..e as usize];
                assert_eq!(list.overlaps(s * P, (e - s) * P), there.iter().any(|p| p.is_some()));
                assert_eq!(list.covered(s * P, e * P), there.iter().all(|p| p.is_some()));
                let naive = list.iter().filter(|v| v.start < e * P && s * P < v.end).last().map(|v| v.end);
                assert_eq!(list.last_overlap(s * P, e * P), naive);
            }
        }
    }
}

#[test]
fn edges() {
    let mut l = VmaList::new();
    l.remove_range(0, 10 * P);
    assert!(l.find(0).is_none() && l.last_overlap(0, u64::MAX).is_none());
    l.insert(region(2, 4, true));
    assert!(!l.overlaps(0, 2 * P) && !l.overlaps(4 * P, P) && l.overlaps(3 * P, u64::MAX - 3 * P));
    assert!(l.overlaps(1, u64::MAX), "a length that overflows");
    l.remove_range(3 * P, 3 * P); // nothing
    assert_eq!(l.iter().count(), 1);
    l.insert(region(1, 5, false));
    assert_eq!(l.iter().count(), 1);
}
