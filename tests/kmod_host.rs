// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (c) 2026 noxio-dev
//
// Host-side tests of the module loader's pure half
// (sys/kern/src/kmod/elf_core.rs), compiled unchanged, on the modules of
// build/modules (`make modules`) and on damaged copies of them.
//
//   rustc --edition 2021 --test tests/kmod_host.rs -o build/kmod_host && build/kmod_host

extern crate alloc;

#[path = "../sys/kern/src/kmod/elf_core.rs"]
mod elf_core;

use elf_core::*;

const BASE: u64 = 0xFFFF_FFFF_B000_0000;
const KERNEL: u64 = 0xFFFF_FFFF_8020_0000;

fn module(name: &str) -> Vec<u8> {
    std::fs::read(format!("build/modules/{name}.kmod")).expect("run `make modules` first")
}

fn exports(_: &str) -> Option<u64> {
    Some(KERNEL)
}

fn u(b: &[u8], o: usize, n: usize) -> usize {
    (0..n).rev().fold(0, |v, i| v << 8 | b[o + i] as usize)
}

/// Offset of the header of the first section `want` accepts (type, flags).
fn header(f: &[u8], want: impl Fn(usize, usize) -> bool) -> usize {
    let (off, n) = (u(f, 40, 8), u(f, 60, 2));
    (0..n).map(|i| off + i * 64).find(|&h| want(u(f, h + 4, 4), u(f, h + 8, 8))).unwrap()
}

fn whole(f: &[u8]) -> Result<Image, Error> {
    modinfo(f)?;
    Plan::new(f)?.link(BASE, &exports)
}

#[test]
fn links_every_module() {
    for name in ["hello", "e1000", "r8169", "virtio_net"] {
        let f = module(name);
        let p = Plan::new(&f).unwrap();
        assert!(p.rx_end > 0 && p.rx_end <= p.ro_end && p.ro_end <= p.size);
        assert!([p.rx_end, p.ro_end, p.size].iter().all(|n| n % PAGE == 0));
        let i = p.link(BASE, &exports).unwrap();
        assert_eq!(i.bytes.len(), p.size);
        for e in [i.init, i.exit.unwrap()] {
            assert!(e >= BASE && e < BASE + p.rx_end as u64);
        }
    }
}

#[test]
fn reads_modinfo() {
    let f = module("e1000");
    let i = modinfo(&f).unwrap();
    assert!(i.contains(&("name", "e1000")) && i.contains(&("abi", "1")));
    assert!(i.contains(&("pci", "8086:100e")) && i.contains(&("pci", "8086:10d3")));
    let f = module("virtio_net");
    assert!(modinfo(&f).unwrap().contains(&("pci", "1af4:1000")));
}

#[test]
fn calls_reach_the_kernel() {
    // hello's km_init calls km_log: some rel32 call must land on it.
    let f = module("hello");
    let i = Plan::new(&f).unwrap().link(BASE, &exports).unwrap();
    let hit = (0..i.bytes.len() - 5).any(|o| {
        let d = i32::from_le_bytes(i.bytes[o + 1..o + 5].try_into().unwrap());
        matches!(i.bytes[o], 0xE8 | 0xE9) && (BASE + o as u64 + 5).wrapping_add(d as u64) == KERNEL
    });
    assert!(hit);
}

#[test]
fn unknown_symbol_is_named() {
    let f = module("hello");
    let e = Plan::new(&f).unwrap().link(BASE, &|n| (n != "km_log").then_some(KERNEL)).unwrap_err();
    assert_eq!(e, Error::Unknown("km_log".into()));
}

#[test]
fn too_far_from_the_kernel_is_refused() {
    let f = module("hello");
    assert!(Plan::new(&f).unwrap().link(0x1_0000_0000, &exports).is_err());
}

#[test]
fn writable_code_is_refused() {
    let mut f = module("hello");
    let h = header(&f, |_, fl| fl & 6 == 6);
    f[h + 8] |= 1;
    assert_eq!(Plan::new(&f).err(), Some(Error::Bad("a section is writable and executable")));
}

#[test]
fn relocation_outside_its_section_is_refused() {
    let mut f = module("hello");
    let h = header(&f, |t, _| t == 4);
    let r = u(&f, h + 24, 8);
    f[r..r + 8].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(whole(&f).is_err());
}

#[test]
fn huge_bss_is_refused() {
    let mut f = module("e1000");
    let h = header(&f, |_, fl| fl & 2 != 0);
    f[h + 4] = 8; // NOBITS: the size is not bounded by the file any more
    f[h + 32..h + 40].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(Plan::new(&f).is_err());
}

#[test]
fn other_files_are_refused() {
    assert!(whole(b"").is_err());
    assert!(whole(b"#!/bin/sh\n").is_err());
    let mut f = module("hello");
    f[16] = 3; // ET_DYN
    assert!(whole(&f).is_err());
    let mut f = module("hello");
    f[18] = 183; // AArch64
    assert!(whole(&f).is_err());
}

/// Truncated or damaged anywhere: an answer, never a panic.
#[test]
fn damage_never_panics() {
    for name in ["hello", "e1000"] {
        let f = module(name);
        for n in 0..f.len() {
            let _ = whole(&f[..n]);
        }
        for i in 0..f.len() {
            for v in [0x00, 0x7F, 0x80, 0xFF] {
                let mut g = f.clone();
                g[i] = v;
                let _ = whole(&g);
            }
        }
    }
    // Several bytes at once.
    let f = module("virtio_net");
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    for _ in 0..3000 {
        let mut g = f.clone();
        for _ in 0..8 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let n = g.len();
            g[(x >> 16) as usize % n] = x as u8;
        }
        let _ = whole(&g);
    }
}
